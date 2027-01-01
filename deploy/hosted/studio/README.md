# trovato-hosted: the persistent Trovato network install on the Studio

A copy of `/Users/jandrews/trovato-hosted/README.md` and `compose.yaml` on the
Mac Studio, the single host reference install for `deploy/hosted/`. Its
secrets stay in `install.env` there.

One hosted network install (`TENANT_RESOLUTION_METHOD=host`) that every hosted
site move loads its site into. It stays up between runs. Never reinstall,
reset, prune or remove it, its containers, its volumes or any site on it.
Created by BG33 on 2026-12-11.

- **Kernel:** `a050b1509906d0c24dfd52ec91cb34b09806c72f` (`a050b15`, kernel
  `main`, push `CI` run 48809909772 green on every job), image
  `ghcr.io/jeremyandrews/trovato:nightly-a050b15`, pinned by index digest
  `sha256:dd657f727f0211b0e116d75928a309327813dd4eaa0be827ce84cb04da45e0c6`
  (linux/arm64 entry `sha256:3df855174444ba259c95d13a615b16c9b76908a33b38847b04856a381aa12c31`).
- **Compose project:** `trovato-hosted`, `compose.yaml` here. Services
  `postgres` (16), `redis` (7), `mailpit`, `trovato` (serves) and `cron`
  (posts `/cron/<CRON_KEY>` once a minute). Named volumes `pg`, `redis`,
  `mail`, `uploads`. Every service `restart: unless-stopped`.
- **Ports:** HTTP `3100` on `0.0.0.0` (the home LAN reaches it on the Studio's
  address); Mailpit UI `3101` on `127.0.0.1` only.
- **Hosts:** `NETWORK_HOST=trovato.site`, `BASE_DOMAIN=trovato.site`,
  `SITE_URL=http://trovato.site:3100`. A site answers on
  `<site>.trovato.site:3100`; from a phone on the LAN on
  `<site>.10-20-229-200.sslip.io:3100` (a domain each run adds to its own
  site with `trovato site domain add`, on this install only).
  A site created before the move keeps the hostname stored when it was
  created; the new base applies to sites created after it, and an existing
  site is recreated, or its stored domain row is rewritten by the operator,
  to move to `<site>.trovato.site`.
- **Secrets:** `install.env` (mode 0600): the Postgres password, `CRON_KEY`,
  `ENCRYPTION_KEY` (`openssl rand -hex 32`; the network administrator and every
  site owner need a second factor, and an authenticator app needs the key) and
  the network administrator `operator`'s password. Never print or commit it.
- **Site plugins:** `plugins-extra/` (mounted read only, appended to
  `PLUGINS_DIR`; a name the image has needs `PLUGIN_OVERRIDES`), one directory per plugin (`<name>/<name>.info.toml`,
  `<name>.wasm`, `migrations/`). Network policy set at creation:
  `trovato_comments` and `trovato_redirects` are `site_choice` (each site that
  uses them gets them with `trovato site plugin enable`); every other plugin is
  at the default, `required`.

## Running a command

```sh
cd /Users/jandrews/trovato-hosted
dc() { docker compose -p trovato-hosted --project-directory /Users/jandrews/trovato-hosted \
       --env-file /Users/jandrews/trovato-hosted/install.env "$@"; }
dc exec -T trovato ./trovato site member list rudere   # any trovato command
curl -s --resolve rudere.trovato.site:3100:127.0.0.1 http://rudere.trovato.site:3100/
```

A file a command reads (an import, a config directory) must be inside the
container: `docker cp <path> trovato-hosted-trovato-1:/tmp/<name>` first, or
pipe it to `./trovato import -`. A copied file keeps its mode, and user 10001 has to be
able to read it.

## The lock

Before you create, upgrade, restart or load anything into the install:

```sh
PROMPT=BG33   # this run's prompt ID
LOCK=/Users/jandrews/trovato-hosted/.lock
if mkdir "$LOCK"; then
    echo "$PROMPT $$" > "$LOCK/owner"
    # ... the step ...
    rm -rf "$LOCK"
else
    echo "locked by $(cat "$LOCK/owner"): wait, do not remove it"
fi
```

If the lock exists, wait and check every 60 seconds; if the PID in `owner` is
no longer running, remove the stale lock and say so. Reading pages and running
checks need no lock.

## Dump

```sh
PROMPT=BG33 OLD=a050b15   # this run's prompt ID, the kernel commit the install runs now
DUMP=dumps/$PROMPT-pre-$OLD-$(date +%Y%m%d-%H%M%S).dump
dc exec -T postgres pg_dump -U trovato -Fc trovato > "$DUMP"
test -s "$DUMP" && echo "dumped to $DUMP"
```

## Upgrade (holding the lock)

1. Pick the newest kernel `main` commit whose push `CI` run is green on every
   job, and its `nightly-<sha7>` index digest
   (`docker buildx imagetools inspect ghcr.io/jeremyandrews/trovato:nightly-<sha7>`).
2. Record every site's front page status and `<title>` (`curl --resolve`).
3. Dump (above).
   Coming from an image that ran as root (0.107.0 and older, and builds of `main` from before 2027), hand
   over the uploads first, with the new digest already in `compose.yaml`:
   `dc stop trovato cron`, then `dc run --rm --no-deps --user 0:0 --entrypoint chown
   trovato -R 10001:10001 /data/uploads`. The old image still reads them if you go back.
4. Change the digest (and its comment) in `compose.yaml`, then
   `dc up -d --wait`. Migrations run at start.
5. Check every site's front page answers as in 2; append one line to
   `UPGRADES.md` (date, prompt ID, old and new commit, dump file, the check).

## Restore (holding the lock)

```sh
dc stop trovato cron
DUMP=dumps/BG33-pre-a050b15-20261212-010000.dump   # the dump to restore: ls dumps/
test -s "$DUMP"
dc exec -T postgres pg_restore -U trovato -d trovato --clean --if-exists --single-transaction < "$DUMP"
# put the old digest back in compose.yaml
dc up -d --wait
```

Record it in `UPGRADES.md`.
