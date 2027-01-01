## The image runs as user 10001, and compose keeps its databases to this machine

**Who this affects:** every install that runs the published image with a volume for
its uploads or its search index, every image built on it, and everyone who uses
`docker-compose.yml`. An install from a binary changes nothing. Nor does one that
already sets user 10001, as the manifests for AWS do.

**Hand over each volume once,** with the servers stopped. Until then the new server
refuses to start and prints the command. Use the directory your volume is mounted on.

Docker:

```sh
docker run --rm --user 0:0 --entrypoint chown -v VOLUME:/app/uploads \
  ghcr.io/jeremyandrews/trovato:TAG -R 10001:10001 /app/uploads
```

Compose:

```sh
docker compose stop SERVICE
docker compose run --rm --no-deps --user 0:0 --entrypoint chown SERVICE -R 10001:10001 /app/uploads
docker compose up -d
```

Kubernetes: the commands, for a volume whose driver ignores `fsGroup`, are in
[docs/deployment/container-user.md](docs/deployment/container-user.md#handing-over-a-volume).
Take the `securityContext` of `deploy/kubernetes/deployment.yaml` and
`deploy/kubernetes/migrate-job.yaml` into your own manifests.

With servers running, where the release allows it:
[the order and the commands](docs/deployment/container-user.md#with-servers-running).
Going back to an image that ran as root needs nothing.

**An image built on Trovato's** that installs something needs two lines:

```dockerfile
USER root
# your own RUN steps
USER 10001:10001
```

**A file you mount for a command to read,** such as one for `trovato import`, has to be
readable by user 10001.

**`docker-compose.yml`** publishes PostgreSQL and Redis on `127.0.0.1` only. To open
one to your network again, set a password of your own, then in `.env`:

```sh
POSTGRES_BIND=0.0.0.0
REDIS_BIND=0.0.0.0
```

Its `full` profile runs the newest release, no longer the nightly build. A database a
nightly build has migrated does not go back, so to keep yours, set in `.env`:

```sh
TROVATO_TAG=nightly
```
