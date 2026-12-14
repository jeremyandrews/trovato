CI pulls far fewer images from Docker Hub, so a bad minute there fails
far fewer pull requests. Jobs failed before running a single test with `failed to resolve reference
"docker.io/library/postgres:16" ... auth.docker.io/token: 504 Gateway
Timeout` (runs 48864127687 and 48866682656), because every service container
(`postgres:16`, `redis:7`), the Cluster job's compose services
(`redis:7-alpine`, `haproxy:2.9-alpine`), the Dockerfile's base images in
the Cluster build and the Trivy scan were anonymous Docker Hub pulls. They
now come from Docker's own mirror of the official images on Amazon ECR
Public (`public.ecr.aws/docker/library/...`, through the Dockerfile's
existing `BASE_REGISTRY` argument for the build) and from Aqua Security's
GHCR for Trivy, with the same tags and the same manifest digests. A new
check, `scripts/ci-check-image-registries.py`, run first in the Format job
and by `scripts/pre-commit-check.sh`, fails when a workflow, a compose
file or a CI script names a Docker Hub image again. Two images
stay on Docker Hub, on the check's allowlist, because their publishers push
them nowhere else: `pgvector/pgvector` and the Cluster build's BuildKit
builder, `moby/buildkit:buildx-stable-1`; the jobs that pull them can still
fail during a Docker Hub outage.
