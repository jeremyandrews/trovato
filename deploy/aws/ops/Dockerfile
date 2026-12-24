# The image of the two monthly drills (kubernetes/drills): psql, the AWS CLI,
# kubectl, curl and jq, and the scripts themselves. No Trovato in it: the
# restore drill runs the site from the site's own image. Built and pushed by
# deploy/aws/scripts/setup-drills.sh, from deploy/aws:
#
#   docker build -f ops/Dockerfile .
#
# Base images are pinned by digest, as the site's are (decision 9;
# scripts/ci-check-pinned-images.sh).
FROM public.ecr.aws/aws-cli/aws-cli:2.32.0@sha256:4255e1b5d8f89b094e3a8afc785b302c62367612e090bc03cb978f734413c35f AS aws

FROM registry.k8s.io/kubectl:v1.35.12@sha256:6c5c828dd5bfeb75788e968820ce2048b625729e1f806ef8c6c24f711f562734 AS kubectl

FROM public.ecr.aws/docker/library/postgres:16-bookworm@sha256:13549a9e842d6c688c77087e518976f54fa998fb961eeb642e9f86ff0af27caa
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl jq \
    && rm -rf /var/lib/apt/lists/*
COPY --from=aws /usr/local/aws-cli /usr/local/aws-cli
RUN ln -s /usr/local/aws-cli/v2/current/bin/aws /usr/local/bin/aws
COPY --from=kubectl /bin/kubectl /usr/local/bin/kubectl
COPY scripts/restore-drill.sh scripts/restore-files.sh scripts/restore-site.sh scripts/failover-drill.sh /ops/
USER 10001:10001
WORKDIR /tmp
HEALTHCHECK NONE
ENTRYPOINT []
CMD ["/ops/restore-drill.sh", "--dry-run"]
