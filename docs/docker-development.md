# Docker Development Guide

Trovato supports three Docker workflows depending on your needs.

## Quick Reference

| I want to... | Command | Needs Rust? |
|---|---|---|
| Develop Trovato natively | `docker compose up -d` | Yes |
| Develop without installing Rust | `docker compose --profile dev up -d` | No |
| Run a pre-built Trovato | `docker compose --profile full up -d` | No |

---

## Option 1: Native Development (Recommended)

For contributors with Rust installed. Docker provides only Postgres and Redis.

```bash
# Start database services
docker compose up -d

# Build and run Trovato natively (fast incremental builds)
cargo run --release --bin trovato

# Visit http://localhost:3000/install
```

This is the fastest workflow — native `cargo build` uses incremental compilation, so rebuilds after code changes take seconds.

**Prerequisites:** Rust 1.85+ (`rustup`), `wasm32-wasip1` target (`rustup target add wasm32-wasip1`)

### The database roles

The kernel connects as `trovato`, which is not a superuser, as on a production
site: what needs a superuser fails here too. `docker/postgres/init` makes the roles
when the volume is new:

| Role | What it is |
|---|---|
| `trovato` | The kernel and the tests log in as it. `POSTGRES_USER` and `POSTGRES_PASSWORD` in `.env` name it. |
| `trovato_owner` | Owns every database and what is in it. `trovato` acts as it from the first statement, so what it creates is the owner's. Nobody logs in as it. |
| `trovato_superuser` | The server's superuser, with no password: it logs in only inside the container. |

`trovato` may create databases, so a database for the tests is one command:

```bash
docker compose exec postgres createdb -U trovato trovato_test
```

To load a dump into a new database, leave out the roles and comments it names,
because the comment on pgvector belongs to a superuser:

```bash
docker compose exec postgres createdb -U trovato restored
docker compose exec -T postgres pg_restore -U trovato -d restored \
  --no-owner --no-acl --no-comments --exit-on-error < site.dump
```

A database that `trovato_superuser` creates is not the kernel's to write in. A
volume from before the roles were split still has `trovato` as its superuser;
[UPGRADING.md](../UPGRADING.md#the-development-database-role-is-not-a-superuser)
has the commands to move it.

---

## Option 2: Dev Container (No Rust Required)

For contributors who don't have Rust installed, or who want a reproducible development environment. The dev container provides the full Rust toolchain, clippy, rustfmt, WASM target, and database clients.

### Command Line

```bash
# Start Postgres, Redis, and the dev container
docker compose --profile dev up -d

# Open a shell in the dev container
docker compose exec dev bash

# Inside the container — full Rust toolchain available:
cargo build --release --bin trovato
cargo test --all
cargo clippy --workspace --all-targets -- -D warnings

# Run the server (accessible at http://localhost:3000 from your host)
cargo run --release --bin trovato
```

Your source code is mounted from the host at `/workspace`. Edit files with any editor on your host machine — changes are visible inside the container immediately.

Build artifacts are stored in Docker volumes (`cargo-registry`, `cargo-git`, `target-dir`) so they persist across container restarts and incremental builds stay fast.

### VS Code Dev Containers

If you use VS Code with the [Dev Containers extension](https://marketplace.visualstudio.com/items?itemName=ms-vscode-remote.remote-containers):

1. Open the Trovato repo in VS Code
2. VS Code detects `.devcontainer/devcontainer.json` and prompts "Reopen in Container"
3. Click it — VS Code builds the dev container and connects
4. The integrated terminal is inside the container with the full Rust toolchain
5. rust-analyzer, clippy, and formatting work automatically

### JetBrains (RustRover / IntelliJ)

JetBrains IDEs support Docker-based interpreters. Configure a Remote Rust Toolchain pointing to the `dev` service.

### First Build

The first `cargo build` inside the dev container downloads and compiles all dependencies. This takes several minutes. Subsequent builds use cached artifacts and are much faster.

```bash
# Inside the dev container:

# Build kernel
cargo build --release --bin trovato

# Build WASM plugins
cargo build --target wasm32-wasip1 --release -p trovato_search

# Install a plugin
cargo run --release --bin trovato -- plugin install trovato_search

# Run tests
cargo test -p trovato-kernel --lib

# Start the server
cargo run --release --bin trovato
# Visit http://localhost:3000/install from your host browser
```

### Working Through the Tutorial

The [tutorial](tutorial/part-01-hello-trovato.md) runs the kernel image that
Ritrovo pins rather than a build from this checkout, so it does not need the dev
container. The container is still the place to poke at the database and Redis
while you work on the kernel itself:

```bash
# Connect to the database
psql $DATABASE_URL

# Check Redis
redis-cli -u $REDIS_URL ping
```

---

## Option 3: Pre-built Runtime

For evaluators who just want to see Trovato running without building anything.

```bash
# Pull the newest release and start everything (fast — no compilation)
docker compose --profile full up -d

# Visit http://localhost:3001/install
```

This runs `ghcr.io/jeremyandrews/trovato:latest`, the newest release. The image includes the compiled kernel, all WASM plugins, templates, and static assets.

To run another build, set `TROVATO_TAG` in `.env`: `nightly` is built from `main` on every push, and a version such as `0.107.0` is that release. A database a newer build has migrated cannot go back to an older one, so start with new volumes (`docker compose --profile full down -v` deletes the old ones and everything in them).

```bash
TROVATO_TAG=nightly docker compose --profile full up -d
```

`docker compose --profile full pull` fetches a newer image of the same tag.

The image runs as user 10001, not as root. [The user the container runs as](deployment/container-user.md) says what it may write and how to give it a volume of your own.

To build locally instead of pulling:

```bash
# Build from source (first time takes ~15 minutes for Rust compilation)
docker compose --profile full up --build -d
```

### Nightly vs Release Images

| Tag | When Built | Use For |
|---|---|---|
| `nightly` | Every push to `main` | Preview latest features, testing |
| `nightly-abc1234` | Every push to `main` | Pin to a specific commit |
| `1.0.0`, `1.0`, `1` | On version tags | Production deployments |
| `latest` | On version tags | Production (latest stable) |

All images are published to `ghcr.io/jeremyandrews/trovato`.

---

## Opening a database port

`docker-compose.yml` publishes PostgreSQL and Redis on `127.0.0.1`, so only programs on this machine reach them. The default password is public and Redis has none. To reach one from another machine on purpose, set the address in `.env`, and give PostgreSQL a password of your own before its volume is made:

```bash
POSTGRES_PASSWORD=<output of openssl rand -hex 24>
POSTGRES_BIND=0.0.0.0
REDIS_BIND=0.0.0.0
```

The password is set when the volume is new; changing it in `.env` later does not change it in the database. Use letters and digits only, because compose puts it into the server's `DATABASE_URL` as it is. An address of one network card, such as `192.168.1.10`, opens the port on that network alone.

---

## Troubleshooting

### Port 5432 already in use

A local PostgreSQL is already running on port 5432. Either stop it or set `POSTGRES_PORT` in `.env` (`REDIS_PORT` for Redis).

### Port 3000 already in use

Another process is using port 3000. Kill it or change the port mapping. If you're switching between native and Docker development, make sure to stop one before starting the other.

### Slow builds in dev container

The first build downloads and compiles all dependencies. Subsequent builds are fast because the `target-dir`, `cargo-registry`, and `cargo-git` volumes persist between container restarts. If you need to reset:

```bash
# Remove build caches (forces full rebuild)
docker volume rm trovato_target-dir trovato_cargo-registry trovato_cargo-git
```

### Database connection refused

Make sure Postgres is healthy before starting the server:

```bash
docker compose ps
# postgres should show "healthy"
```

### Redis connection refused

Same as above — check `docker compose ps` for Redis health.
