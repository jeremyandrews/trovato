# Trovato production runtime image.
# Multi-stage: compiles kernel + WASM plugins, copies into slim runtime.
# For development, use .devcontainer/ instead (full Rust toolchain).

# ---- Build stages ----
#
# The dependency build is its own layer, so a change to the workspace's own
# source does not recompile the ~400 crates underneath it. `cargo chef
# prepare` reduces the workspace to its manifests and lockfile (workspace
# member versions masked, so a version bump is not a dependency change; the
# planner stage below leaves out what else cannot change one), and
# `cargo chef cook` builds exactly the dependencies `cargo build --release
# --bin trovato` needs. The layer is only rebuilt when a Cargo.toml,
# Cargo.lock or a library or main binary target changes, or the base image
# moves.
#
# CI's Cluster image job builds this file on every push to main, and on a pull
# request that changes something the build reads specially (this file, a
# manifest, the toolchain, a script it runs; crates/ci-tools/src/changed_jobs.rs has
# the list). The dependencies take 9 to 20 minutes there and the kernel after
# them 11 to 16 (December 2026). The `cook` stage below is cached on each push
# to main and read by every run, so a branch that does not change dependencies
# starts from the cooked layer. Any other pull request compiles nothing here:
# scripts/ci-cluster-image.sh builds the runtime stage alone, with the `builder`
# and `runtime-base` stages replaced by the programs that run built and a base
# they start in. So keep those two names, and have the runtime stage take what is
# compiled from the `builder` stage alone.
# Base images are pinned by digest (BG16, decision 9) and moved only by a pull
# request; CI refuses an unpinned FROM (scripts/ci-check-pinned-images.sh).
# BASE_REGISTRY changes where they come from, never what they are: Docker
# Hub by default, or the same digests through the account's ECR pull-through
# cache of ECR Public when Docker Hub is down (deploy/aws/README.md,
# Building when an upstream is down).
ARG BASE_REGISTRY=docker.io/library

FROM ${BASE_REGISTRY}/rust:1-bookworm@sha256:75d26c23c24cc6ea1cdabf0714a6bff8fd7bf3248716043fd7ae86dac7f41b94 AS chef

WORKDIR /usr/src/trovato

# The pinned toolchain, before anything is built. Without it here the cooked
# dependencies were built by the image's own stable Rust, the `COPY . .` below
# then brought in rust-toolchain.toml, rustup switched to the pinned version,
# and every crate was compiled again by the other compiler.
COPY rust-toolchain.toml .

RUN apt-get update && apt-get install -y --no-install-recommends \
    cmake pkg-config libssl-dev \
    && rm -rf /var/lib/apt/lists/*

RUN rustup target add wasm32-wasip1

# Pinned so that the recipe format, and with it the cooked layer's cache key,
# only moves when this line does.
RUN cargo install cargo-chef --version 0.1.78 --locked

# The recipe lists every target cargo can find in every workspace member, and
# the cooked layer's cache key is the recipe. So the targets the image never
# builds (tests, benches, examples, the extra binaries in src/bin, and a
# src/main.rs beside a library) are deleted before it is written: with them in
# it, a pull request that only added a test file changed the recipe and rebuilt
# every dependency, about ten minutes of the Cluster job (B219b). A target its
# Cargo.toml declares, as the kernel's own binary is, stays in the recipe:
# it only changes with that manifest. `cargo chef prepare --bin` does not leave
# the test targets out: it drops workspace members, not the targets of those it
# keeps. Nothing is lost, as only recipe.json leaves this stage; the builder
# stage copies the whole tree again.
# find hands each path over whole, never through the shell's word splitting:
# scripts/ci-check-docker-recipe.sh runs these commands on a developer's machine
# too, and fails CI if a new test file changes the recipe.
#
# The fields of [package] and [workspace.package] that only describe a crate
# are deleted as well: a reworded `description` in one plugin changed the recipe
# and rebuilt every dependency (B575az). scripts/docker-recipe-manifests.pl says
# which, and nothing a dependency build reads is among them. The builder stage
# compiles from the manifests as they are.
FROM chef AS planner
COPY . .
RUN find . -mindepth 2 -name Cargo.toml -exec sh -c 'for manifest; do \
      crate=${manifest%/*}; \
      rm -rf "$crate/tests" "$crate/benches" "$crate/examples" "$crate/src/bin"; \
      if [ -f "$crate/src/lib.rs" ] && [ -f "$crate/src/main.rs" ]; then \
        grep -q "src/main\.rs" "$manifest" || rm -f "$crate/src/main.rs"; \
      fi; \
    done' sh {} + && \
    find . -name Cargo.toml -exec perl scripts/docker-recipe-manifests.pl {} + && \
    cargo chef prepare --recipe-path recipe.json

# What a release is built from, and nothing else to fetch: the toolchain and
# tools of `chef`, and every crate Cargo.lock names (decision 9). The release
# workflow pushes it to ECR as trovato/builder:<hash of Cargo.lock>; with
# crates.io or GitHub down it takes the place of `chef`, and cargo asks the
# network for nothing (deploy/aws/README.md, Building when an upstream is down):
#
#   docker buildx build --build-context chef=docker-image://<builder> .
FROM chef AS fetch
COPY . .
RUN cargo fetch --locked

FROM chef AS offline-builder
COPY --from=fetch /usr/local/cargo/registry /usr/local/cargo/registry
ENV CARGO_NET_OFFLINE=true
# It has everything the lock file names, or it is not made.
RUN --network=none --mount=type=bind,source=.,target=/usr/src/trovato \
    cd /usr/src/trovato && cargo metadata --locked --offline --format-version 1 >/dev/null

# The dependencies alone, as their own target: the Cluster dependency layer job
# in ci.yml builds and caches this stage by name, and the Cluster job reads it.
FROM chef AS cook
COPY --from=planner /usr/src/trovato/recipe.json recipe.json
RUN cargo chef cook --release --bin trovato --recipe-path recipe.json

FROM cook AS builder
COPY . .

# The kernel, which serves MCP itself at /mcp (docs/deployment/multi-server.md,
# What the image carries).
RUN cargo build --release --bin trovato

RUN cargo build --target wasm32-wasip1 --release \
    -p trovato_blog -p trovato_media -p trovato_redirects \
    -p trovato_audit_log -p trovato_scheduled_publishing \
    -p trovato_content_locking -p trovato_webhooks \
    -p trovato_image_styles -p trovato_oauth2 \
    -p trovato_categories -p trovato_comments \
    -p trovato_locale -p trovato_content_translation \
    -p trovato_config_translation -p trovato_block_editor \
    -p trovato_search -p trovato_ai -p trovato_seo \
    -p trovato_page_builder -p trovato_captcha \
    -p trovato_series -p trovato_spam \
    -p trovato_book -p trovato_contact -p trovato_doc_ingest \
    -p trovato_mail_postmark \
    -p goose \
    -p trovato_field_access_ref

# ---- Runtime stage ----
# The base has a name of its own so that CI can put another in its place (see
# the top of this file).
FROM ${BASE_REGISTRY}/debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e AS runtime-base

FROM runtime-base

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates libssl3 curl \
    && rm -rf /var/lib/apt/lists/*

# The user the server runs as, by number, so that Kubernetes can check
# runAsNonRoot. deploy/aws/kubernetes/site/ runs it as the same one.
RUN groupadd --gid 10001 trovato \
    && useradd --uid 10001 --gid 10001 --no-log-init --no-create-home \
       --home-dir /nonexistent --shell /usr/sbin/nologin trovato

WORKDIR /app

COPY --from=builder /usr/src/trovato/target/release/trovato .

# Assemble plugin directories: WASM binary + metadata + migrations + the
# plugin's assets (page builder components, templates, static files).
# Directory names match crate names (trovato_ prefix convention). Only a plugin
# built above gets a directory: a manifest with no module behind it is a plugin
# the loader discovers and then cannot load (BL-122), so the in-tree test and
# reference plugins, which are not built here, are not shipped. The one
# exception is trovato_field_access_ref, built above on purpose: the reference
# tap_field_access plugin, disabled by default, whose rules a site sets in
# config, so a site can turn on field access rules without building a plugin
# (BL-122). trovato_mail_postmark is a stock plugin, also disabled by default: an
# install whose host offers no SMTP sends mail with it (docs/deployment/mail-slot.md).
# scripts/ci-check-image-contents.sh fails CI if either goes missing.
COPY --from=builder /usr/src/trovato/target/wasm32-wasip1/release/*.wasm /tmp/wasm/
COPY --from=builder /usr/src/trovato/plugins/ /tmp/plugin-src/
RUN for wasm in /tmp/wasm/*.wasm; do \
      name=$(basename "$wasm" .wasm); \
      src="/tmp/plugin-src/$name"; \
      [ -d "$src" ] || continue; \
      mkdir -p "plugins/$name"; \
      cp "$wasm" "plugins/$name/"; \
      cp -f "$src"/*.info.toml "plugins/$name/" 2>/dev/null || true; \
      for asset in migrations components templates static; do \
        [ -d "$src/$asset" ] && cp -r "$src/$asset" "plugins/$name/" || true; \
      done; \
    done && \
    rm -rf /tmp/wasm /tmp/plugin-src

COPY templates/ templates/
COPY static/ static/
COPY themes/ themes/

# What the server and its commands write, and nothing else under /app is theirs:
#   uploads          uploaded files and their image styles (UPLOADS_DIR)
#   static/pagefind  the search index (PAGEFIND_OUTPUT_DIR), built first in a
#                    directory beside it. So the user may make entries in static/,
#                    and the sticky bit keeps it from renaming or removing those
#                    of root, the shipped files.
#   config           where `trovato config export` writes unless told where
#   /data, /shared   the volumes the documentation mounts. A new named volume
#                    takes its owner from the directory it is mounted on.
# Everything else stays root's, and readable whatever the umask of the checkout
# this was built from. docs/deployment/container-user.md has the whole list.
RUN mkdir -p uploads static/pagefind config /data/uploads /data/pagefind /shared \
    && find /app \( -type d ! -perm -005 -o -type f ! -perm -004 \) -exec chmod a+rX {} + \
    && chown -R 10001:10001 uploads static/pagefind config /data /shared \
    && chgrp 10001 static && chmod 1775 static

# Written by scripts/sync-version.sh, as crates/kernel/src/release.rs is: the
# release, the one it upgrades from with servers running, and whether it is a
# rollback floor (UPGRADING.md).
LABEL io.trovato.version="0.108.0"
LABEL io.trovato.previous-release="0.107.0"
LABEL io.trovato.rollback-floor="no"

EXPOSE 3000

HEALTHCHECK --interval=10s --timeout=3s --start-period=5s \
    CMD curl -f http://localhost:3000/health/live || exit 1

# Last, so that every step above is root's. An image built FROM this one that
# installs something says USER root first and this line again after
# (docs/deployment/container-user.md).
USER 10001:10001

CMD ["./trovato"]
