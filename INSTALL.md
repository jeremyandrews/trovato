 A value of commas only refuses to start. |See [docs/deployment/human-check-slot.md](docs/deployment/human-check-slot.md). |# Installing Trovato CMS

This guide walks through a fresh installation of Trovato CMS from source.

## Docker Alternative

If you don't have Rust installed, you can use Docker for the full development environment:

```bash
docker compose --profile dev up -d
docker compose exec dev bash
# Full Rust toolchain available inside the container
```

To try the newest release without building anything, run `docker compose --profile full up` and
open http://localhost:3001. `TROVATO_TAG=nightly` in `.env` runs the newest build of `main` instead.
In both, PostgreSQL and Redis are published on this machine only, until `POSTGRES_BIND` or
`REDIS_BIND` in `.env` [opens one](docs/docker-development.md#opening-a-database-port).

See [Docker Development Guide](docs/docker-development.md) for details. The published image runs as
user 10001, not as root: [what it may write, and how to hand it a volume](docs/deployment/container-user.md).

## Prerequisites

- **Rust** (stable toolchain, 2024 edition): install via [rustup](https://rustup.rs/)
- **PostgreSQL 15+**: running and accessible
- **Redis 7+**: running on default port (6379)

Verify your toolchain:

```bash
rustc --version   # 1.85+ recommended
psql --version    # 15+
redis-cli ping    # should print PONG
```

## 1. Create the Database

```bash
psql -c "CREATE USER trovato WITH PASSWORD 'trovato';"
psql -c "CREATE DATABASE trovato OWNER trovato;"
```

Or, if your PostgreSQL is configured for peer/trust authentication:

```bash
createdb trovato
```

## 2. Configure Environment

Copy the example environment file and edit as needed:

```bash
cp .env.example .env
```

The defaults work for local development:

```env
PORT=3000
DATABASE_URL=postgres://trovato:trovato@localhost:5432/trovato
REDIS_URL=redis://127.0.0.1:6379
DATABASE_MAX_CONNECTIONS=10
# To log every request at DEBUG again: RUST_LOG=info,tower_http=debug,sqlx=warn
RUST_LOG=info,sqlx=warn
```

Then give the site its encryption key. Every administrator needs a second factor
(an authenticator app on a phone, or a passkey), and an authenticator app needs
`ENCRYPTION_KEY`. Generate one and add it to `.env`:

```bash
echo "ENCRYPTION_KEY=$(openssl rand -hex 32)" >> .env
```

Keep a copy of it with your other secrets: an account's authenticator app opens
with this key alone. Without it nobody can set up an authenticator app, only a
passkey, which works over `https://` or on `localhost`; where neither works the
administrator is not asked for a second factor, and every admin page says so.

### Optional Settings

| Variable | Default | Description |
|----------|---------|-------------|
| `PORT` | `3000` | HTTP server port |
| `SITE_URL` | `http://localhost:<PORT>` | The site's public base URL. Every absolute address the kernel emits is built from it: `sitemap.xml`, the `Sitemap:` line in `robots.txt`, the RSS feeds, `<link rel="canonical">`, the Open Graph tags and the links in outgoing mail. Set it to the scheme and host visitors actually use, or a crawler is handed addresses that resolve to a developer's laptop. A trailing slash is ignored. |
| `DATABASE_MAX_CONNECTIONS` | `10` | PostgreSQL connection pool size |
| `RUST_LOG` | `info,sqlx=warn` | Log filter, in `RUST_LOG` format; `info,tower_http=debug,sqlx=warn` also logs every request at DEBUG |
| `PLUGINS_DIR` | `./plugins` | Plugin search path. Several directories may be given, separated by `:`. List the directory of the plugins that ship with Trovato first: a plugin whose name starts with `trovato_` or `test_` loads from the first directory only, and a name held by two directories loads from neither, unless `PLUGIN_OVERRIDES` lists it. |
| `PLUGIN_OVERRIDES` | *(empty: none)* | Plugin names, comma separated, that a directory other than the first of `PLUGINS_DIR` may provide. A listed `trovato_` or `test_` name loads from there, and of two directories holding a listed name the later one wins. It never allows a name the kernel uses for itself. See [plugin names](docs/plugin-development.md#plugin-names). |
| `UPLOADS_DIR` | `./uploads` | Path for file uploads. The server checks at startup that it can write, read and delete a file there, and refuses to start if it cannot. Where the directory belongs to another user, it prints the `chown` to run. |
| `FILES_URL` | `/files` | Base URL that uploaded files are served under |
| `UPLOAD_MAX_FILE_SIZE` | `10MiB` | The largest upload this process accepts, in bytes or with a `KiB`, `MiB` or `GiB` suffix (`25MiB`). Administrators can set lower limits, site wide, per file type group and per role, on `/admin/config/media`, never higher ones. A value above `1GiB`, or one that is not a size, refuses to start. **An upload is held in memory** (the request body, then the file, which can be copied once more to strip image metadata), so the number of uploads that can run at once times this value must fit in the memory you give the process; raise it only as far as that allows. |
| `FILE_STORAGE` | `local` | Where uploads are kept: `local` (the `UPLOADS_DIR` directory) or `s3` (an S3 compatible bucket, below). Any other value refuses to start. |
| `S3_BUCKET` | none | The bucket, required with `FILE_STORAGE=s3`. The server checks at startup that it can write, read and delete an object there: it refuses to start on a definite answer (no such bucket, access denied, wrong region), and logs the error and starts when the store does not answer, so a pod restarted during an outage does not crash loop. |
| `S3_REGION` | `AWS_REGION` or `AWS_DEFAULT_REGION`, else `us-east-1` | The bucket's region. |
| `S3_ENDPOINT` | AWS | A non-AWS S3 compatible store, for example `http://127.0.0.1:9000` for MinIO. The standard `AWS_ENDPOINT_URL_S3`, if set, overrides it; `AWS_ENDPOINT` is used when neither is set. |
| `S3_PREFIX` | none | A key prefix, for a bucket shared with other sites. Everything under it (or in the whole bucket, without one) is served as this site's files, and an object with no record is served to anyone, so store nothing else there: give each site sharing a bucket its own prefix, never one inside another's (`a` and `a/b`). |
| `S3_ALLOW_HTTP` | `false` | Allow a plain `http://` endpoint (a local MinIO only). |
| `SERVE_UNMANAGED_FILES` | `true` | Whether `/files/` and an image style derivative may serve a stored path with no `file_managed` row. Set to `false` on a ported or hosted site once every migrated file has a `file` record (`trovato import`): see "Serving uploaded files" below. |
| `TEMPLATES_DIR` | `./templates` | Tera template search path. Several directories may be given, separated by `:`; later ones override templates of the same name. |
| `THEMES_DIR` | `./themes` | Where themes are found, one directory per theme holding `theme.toml` (`name`, `description`, optional `screenshot`), `templates/` laid over the stock templates, and `static/` served at `/static/themes/<name>/`. Several directories may be given, separated by `:`; a later one's theme replaces an earlier one of the same name. Chosen at `/admin/appearance`. |
| `STATIC_DIR` | `./static` | Static asset search path, served under `/static`. Several directories may be given, separated by `:`; later ones override assets of the same path. The generated Pagefind index is written to the first directory unless `PAGEFIND_OUTPUT_DIR` says otherwise. |
| `PAGEFIND_OUTPUT_DIR` | `pagefind` under the first `STATIC_DIR` | Where the Pagefind index is built and served from; its URL stays `/static/pagefind/`. The kernel builds the index itself; no `pagefind` binary is needed. Each rebuild is made in a directory beside it and its files moved in, so its parent must be writable. On several servers, point it into the shared volume. |
| `CORS_ALLOWED_ORIGINS` | `*` | Comma-separated allowed origins |
| `COOKIE_SAME_SITE` | `strict` | Cookie SameSite policy (`strict`, `lax`, `none`) |
| `COOKIE_SECURE` | `always` | Whether the session cookie is `Secure`: `always` or `never`. Leave it at `always` for any site reached over HTTPS. `never` is for a plain HTTP LAN or development site only. See "Serving over plain HTTP" below. |
| `SLOT_MAIL_TRANSPORT` | `builtin` | Which provider sends mail: `builtin` (SMTP), `plugin:<machine name>`, or a comma separated chain such as `plugin:trovato_mail_postmark,builtin`. A named plugin must be installed, enabled and offer the `mail.transport` slot, or the server refuses to start. With a plugin chosen, `SMTP_HOST` is no longer required. See [docs/deployment/mail-slot.md](docs/deployment/mail-slot.md). |
| `SLOT_MAIL_TRANSPORT_BULK` | what `SLOT_MAIL_TRANSPORT` resolves to | The chain for bulk mail (a message with an unsubscribe address). |
| `SLOT_TEXT_TRANSLATE` | `builtin` | Which provider fills "Prefill with machine translation": `builtin` (the site's AI provider) or `plugin:<machine name>`; exactly one. Item text goes to that provider. See [docs/deployment/text-translate-slot.md](docs/deployment/text-translate-slot.md). |
| `SLOT_MESSAGE_SEND` | `builtin` | Which provider sends text messages (SMS or a chat gateway): `builtin` refuses every send, or `plugin:<machine name>`, or a comma separated chain such as `plugin:trovato_message_twilio,plugin:other`. A named plugin must be installed, enabled and offer the `message.send` slot, or the server refuses to start. See [docs/deployment/message-slot.md](docs/deployment/message-slot.md). |
| `MESSAGE_DAILY_LIMIT` | `200` | Text messages one site may queue per 24 hours (0 is no limit; a negative or unreadable value is the default). |
| `MESSAGE_RECIPIENT_HOURLY_LIMIT` | `5` | Text messages to one recipient per hour (0 is no limit; a negative or unreadable value is the default). |
| `MESSAGE_SENDER` | *(unset)* | The sender id handed to the message provider. |
| `SLOT_GEO_GEOCODE` | `builtin` | Which provider turns an address into coordinates: `builtin` (answers "not available"), `plugin:<machine name>`, or a comma separated chain. A named plugin must be installed, enabled and offer the `geo.geocode` slot, or the server refuses to start. The address is sent to the vendor of the provider chosen. See [docs/deployment/geocoding.md](docs/deployment/geocoding.md). |
| `GEOCODE_CACHE_DAYS` | `30` | Days a found address stays cached (1 to 3650); an address no provider knows is cached for one day. |
| `SLOT_FILE_SCAN` | `builtin` | Which providers scan every stored file before it is visible: `builtin` (answers clean, changes nothing), `plugin:<machine name>`, or a comma separated list; every provider is asked and any `infected` answer refuses the file. A named plugin must be installed, enabled and offer the `file.scan` slot, or the server refuses to start. A provider that asks for bytes is sent the file. See [docs/design/slots.md](docs/design/slots.md). |
| `FILE_SCAN_ON_ERROR` | `refuse` | What a scanner error (its own error answer, a trap, a timeout, an unreadable answer) means: `refuse` the file, or `accept` it (the file row then records the verdict `error`). |
| `FILE_SCAN_OVERSIZE` | `refuse` | What a file over `FILE_SCAN_MAX_BYTES` means: `refuse` it, or `hash_only`: ask only providers that need the hash, and refuse when there are none. |
| `FILE_SCAN_MAX_BYTES` | `5MiB` | The most bytes a scanner is handed, as bytes or with a `KiB` or `MiB` suffix. The server refuses to start above 6,242,304 bytes (6 MiB less 48 KiB), what fits the 8 MiB tap input limit once base64 encoded, and says so. |
| `SLOT_FORM_HUMAN_CHECK` | `builtin` | Which provider shows and verifies the human check an anonymous visitor passes on the marked forms: `builtin` (shows nothing, changes nothing) or `plugin:<machine name>`; exactly one. A named plugin must be installed, enabled and offer the `form.human_check` slot, or the server refuses to start. Its sources join the Content-Security-Policy at startup, so a change of provider, or of its sources, needs a restart. See [docs/deployment/human-check-slot.md](docs/deployment/human-check-slot.md). |
| `HUMAN_CHECK_FORMS` | `comment_form,user_register,user_password_reset_request,trovato_contact_message` | The form ids the human check guards, comma separated; set, it replaces the default list. Only anonymous visitors are challenged. Sign in (`user_login`) is left out by default because its lockout already limits guessing. A value of commas only refuses to start. |
| `TRUSTED_PROXIES` | *(empty: trust none)* | Reverse proxies whose `X-Forwarded-For` and `X-Forwarded-Proto` are believed, as comma-separated addresses and CIDR ranges. See "Behind a reverse proxy" below. |
| `PLUGIN_HTTP_PRIVATE_ALLOW` | *(empty: no plugin reaches one)* | Lets one named plugin reach one named private or loopback destination and port over HTTP, for example a self-hosted Varnish cache: `<plugin>@<destination>:<port>` entries, comma-separated. See [docs/plugin-development.md](docs/plugin-development.md#reaching-private-addresses-from-plugins). |
| `CLIENT_IP_STORAGE` | `full` | How much of a client address is stored: `full`, `truncated` or `none`. See "Client addresses and privacy" below. |
| `CRON_KEY` | *(none: HTTP cron is disabled)* | Shared secret in the cron URL, `POST /cron/<CRON_KEY>`. Unset, empty or `default-cron-key`, the route refuses every key. Generate one with `openssl rand -hex 32`. The built-in scheduler does not need it. |
| `CRON_INTERVAL_SECS` | *(none)* | Seconds between the built-in scheduler's cron runs, overriding the `cron_interval_secs` site setting (default 300). `0` turns the scheduler off. Unset leaves the site setting in charge; see [Cron](#cron). |
| `TIMER_MAX_CONCURRENT` | *(none)* | Most timers one server fires at once, overriding the timers throttle (default 4). See [Timers](#timers). |
| `TIMER_MAX_PER_PLUGIN` | *(none)* | Most timers one plugin may hold, overriding the throttle (default 10,000). |
| `TIMER_MIN_REPEAT_SECS` | *(none)* | Shortest repeat interval a timer may have, in seconds, overriding the throttle (default 60). |
| `TIMER_MAX_PAYLOAD_BYTES` | *(none)* | Largest JSON payload a timer may carry, overriding the throttle (default 4096, at most 65536). |
| `JWT_SECRET` | *(none)* | Required for OAuth2 plugin (min 32 bytes) |
| `ENCRYPTION_KEY` | *(none)* | Master key for secrets encrypted at rest; set it on every site (see step 2). It seals the key of each account's authenticator app (without it nobody can set up two-factor authentication at `/user/two-factor`, so an administrator, whose role requires a second factor, can only register a passkey, and an account that has an app cannot sign in except with a passkey; where passkeys do not work either, the second factor is not asked for and every admin page says so) and the AI provider keys typed on the admin screen (without it a provider's key can only be named as an environment variable, and a hosted site, which has no such choice, cannot have AI at all): 32 bytes as 64 hex characters or base64, e.g. `openssl rand -hex 32`. Malformed refuses startup. Back it up; changing it makes sealed values unreadable, and the accounts with two-factor authentication then need `trovato user reset-second-factor <user>` |
| `UPDATE_CHECK` | `1` | Whether the kernel may check for Trovato releases. Set to `0` (or `false`/`off`/`no`) for a deployment that must make no outbound requests at all. See "Update checks" below. |
| `UPDATE_CHECK_INTERVAL_SECS` | `86400` | Minimum seconds between update checks |
| `UPDATE_CHECK_ENDPOINT` | GitHub's latest-release API | The endpoint the check asks. Configurable so a test can point it at a local server. |

### Plugin limits

What one call of a plugin may use. The defaults suit every plugin that ships with
Trovato. A plugin that meets a limit gets an error, and the server's log names the
plugin and the limit.

| Variable | Default | What it does |
|---|---|---|
| `PLUGIN_LIMIT_QUERY_ROWS` | `10000` | The most rows one SQL statement of a plugin may return. One more is an error, never a shorter answer. |
| `PLUGIN_LIMIT_QUERY_BYTES` | `16777216` (16 MB) | The most bytes one SQL statement of a plugin may return. |
| `PLUGIN_LOCK_TIMEOUT_MS` | `2000` | How long a plugin's SQL statement waits for a lock, in milliseconds. |
| `PLUGIN_MIGRATION_STATEMENT_TIMEOUT_SECS` | `1800` | How long one statement of a plugin's migration may run, in seconds. Raise it before you upgrade a plugin that rewrites a very large table. |
| `PLUGIN_ENABLE_FUEL` | `true` | Whether the instructions a plugin runs are counted. Off, only the time limit stops a plugin that never ends. |
| `PLUGIN_FUEL_LIMIT` | `10000000000` | The instructions one call may run. |
| `PLUGIN_BACKGROUND_FUEL_LIMIT` | `150000000000` | The same for background work: cron, queue jobs, timers and installing. Unset, it is 1,000,000,000 for each second of `PLUGIN_BACKGROUND_TAP_DEADLINE_SECS` (150), and never less than `PLUGIN_FUEL_LIMIT`. |

A zero for any of these numbers reads as the default. A value is in memory once
before it is counted, so one row of 1 GB, the most PostgreSQL sends, takes 1 GB for a
moment in each call that asks for it. The memory and time limits
are in `crates/kernel/src/config.rs` (`PluginConfig::from_env`).

`.env.example` is the fuller reference, including the `POSTGRES_*` and
`REDIS_PORT` settings that only `docker compose` reads.

### Serving uploaded files

Never point a web server, reverse proxy static location or CDN origin at
`UPLOADS_DIR`. It holds every upload in one tree, including files attached only
to unpublished or restricted content, and the image style derivatives generated
from them under `UPLOADS_DIR/styles/`. The kernel decides access for each file
against the content that references it, so every file must be fetched through
the kernel's `/files/` routes. A proxy in front of the kernel may cache what the
kernel marks `public`; responses it marks `private, no-store` must not be kept.

With `FILE_STORAGE=s3` the same holds for the bucket: never make it public or
hand out its URLs. Only the servers' own credentials should be able to read it;
files reach readers through `/files/`. The credentials are not Trovato
settings: the S3 client reads the standard AWS sources (an EKS Pod Identity or
IRSA role, the instance role, or `AWS_ACCESS_KEY_ID` and
`AWS_SECRET_ACCESS_KEY` for a self hosted store such as MinIO). To move an
existing site's files into a bucket, run `trovato files migrate-to-s3` (see
[docs/cli-reference.md](docs/cli-reference.md#trovato-files-migrate-to-s3)),
with writes stopped (every server scaled to zero and nothing calling `/cron`;
maintenance mode is not enough, as administrators and cron still delete files)
and into an empty bucket or prefix, then switch `FILE_STORAGE` and start the servers. Never
run it again after the switch: a file deleted since would be copied back with no
record, and be served to anyone as an unmanaged file.

A site ported from another CMS (not `trovato files migrate-to-s3`, which only
moves an existing Trovato site's own files between stores) copies its files
into the store before `trovato import` ever runs, and every one of them is an
unmanaged file until its `file` record is imported. Set
`SERVE_UNMANAGED_FILES=false` until that import finishes, so a file the
migration has not yet registered (a private file from the old site, for instance)
is `404` rather than served to anyone; set it back to `true` only once every
migrated file has a row. This is unrelated to `trovato files migrate-to-s3`'s
own "never run it again" rule above, which is about a Trovato site's own
uploads, not an import's `file` records.

The kernel answers `/files/` with the type stored when the upload was validated
and `X-Content-Type-Options: nosniff`; a proxy must pass `Content-Type` through
unchanged. Uploads are limited to 10 MB, and the upload routes accept request
bodies of up to 10 MB plus 64 KiB of multipart framing. A proxy with a smaller
body limit (nginx defaults to 1 MB) must allow at least that on `/file/upload`
and `/api/v1/block-editor/upload`, for example `client_max_body_size 11m;`, or
editors get the proxy's error instead of the kernel's.

### Image metadata

Every JPEG, PNG, GIF and WebP stored through the file service has its EXIF,
GPS, XMP, IPTC, comment and text metadata removed as it is stored, without
changing a pixel, unless the site says otherwise. The choice is on
`/admin/config/media` ("Files and uploads", permission `administer site`):
always remove it (the default), always keep it, or (not yet in effect) let the
uploader choose. When it keeps metadata, "Keep the location too" decides
whether the GPS position, the IPTC location fields and the XMP packet go anyway;
left off, they do. See "Uploaded images lose their metadata by default" in
[UPGRADING.md](UPGRADING.md).

### Behind a reverse proxy

Trovato takes the client address from the TCP connection. Behind a reverse
proxy (nginx, Caddy, HAProxy, a Kubernetes ingress, a CDN) that connection comes
from the proxy, so every visitor would share the proxy's address, its rate-limit
budget and its sign-in lockout counter. Tell Trovato which peers are proxies:

```env
TRUSTED_PROXIES=127.0.0.1,::1
```

That is the whole change for nginx on the same host. List every hop in front of
Trovato, as addresses or CIDR ranges: a load balancer behind a CDN is
`TRUSTED_PROXIES=10.0.0.0/8,<the CDN's published ranges>`; a pod behind an
ingress is the cluster's pod network, for example `TRUSTED_PROXIES=10.42.0.0/16`.

When the connection comes from a listed proxy, Trovato reads `X-Forwarded-For`
from the right, skips the entries that are themselves listed proxies, and takes
the first address that is not one. A proxy that sends no `X-Forwarded-For` may
send `X-Real-IP` instead. A connection from anywhere else is the client, and
its forwarding headers are ignored, so a visitor who connects directly cannot
choose their own address by sending one. The RFC 7239 `Forwarded` header is not
read; every common proxy writes `X-Forwarded-For`.

`X-Forwarded-Proto` is believed only from the same listed proxies. It is how
Trovato learns that the visitor connected over HTTPS, and only then does a
response carry `Strict-Transport-Security`. A site behind a TLS-terminating
proxy must list that proxy in `TRUSTED_PROXIES` to send HSTS at all; with
`TRUSTED_PROXIES` unset, no response carries it, whatever the proxy sends. A
visitor who connects directly cannot ask for HSTS by sending the header.
`COOKIE_SECURE` does not depend on it: the session cookie is `Secure` by
setting, not by header (see "Serving over plain HTTP" below).

The proxy must append to `X-Forwarded-For`, not pass the client's value through
unchanged. For nginx:

```nginx
proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
proxy_set_header X-Forwarded-Proto $scheme;
```

`TRUSTED_PROXIES` is empty by default, which trusts no proxy. An entry that is
not an address or a CIDR range (`10.0.0.0/33`, a hostname, a typo) stops the
server at startup with a message naming it, instead of being dropped and
silently trusting one proxy fewer.

### Serving over plain HTTP

The session cookie, the only cookie Trovato sets (CSRF tokens and "remember me"
live inside the session), is `Secure` by default. A browser keeps a `Secure`
cookie only from an HTTPS page, with one exception for `localhost`, so a site
served over plain HTTP at a LAN address such as `http://192.168.1.20:3000` or
`http://cms.lan` cannot be logged in to: the login answers, the browser drops
the cookie, and the next page is anonymous again.

For that site, and only that site, set:

```env
COOKIE_SECURE=never
SITE_URL=http://192.168.1.20:3000
```

Use `never` only on a plain HTTP LAN or a development machine, never on a site
reachable from the internet. Without `Secure` the browser sends the session
cookie over any plain HTTP request to the host, so anyone on the network path
(a shared Wi-Fi, a hostile router, an ISP) can read it and act as the signed-in
user, an administrator included, without knowing the password. Behind HTTPS,
either directly or through a TLS-terminating proxy, leave it at `always`, even
when the proxy talks plain HTTP to Trovato: the browser sees HTTPS, and that
is what `Secure` is about.

Guard rails: with `never` the server logs a warning naming `COOKIE_SECURE` on
every start, and the site settings page (`/admin/config/site`) shows it under
"Session cookie". `never` is refused at startup when `SITE_URL` is `https://`,
and when `COOKIE_SAME_SITE=none` (browsers reject a `SameSite=None` cookie that
is not `Secure`). Any value other than `always` or `never` is refused too. There
is no `auto`: the flag is fixed at startup, and a per-request guess from the
request scheme is one forwarded header away from the wrong answer.

### Client addresses and privacy

`CLIENT_IP_STORAGE` decides how much of a client address Trovato keeps once the
request is over:

| Value | What is stored |
|-------|----------------|
| `full` (default) | The whole address, as before this setting existed. |
| `truncated` | The network only: IPv4 to its /24 (`203.0.113.77` is kept as `203.0.113.0`), IPv6 to its /48. |
| `none` | Nothing. |

It applies everywhere an address outlives the request: the `ip_address` column
of the security audit log (`security_audit_log`, NULL under `none`) and of the
audit log plugin's `audit_log` (the empty string under `none`, since that column
cannot be NULL), the client address on sign-in lockout warnings in the site log
(`system_log`), the address shown on a user's device list (the session index in
Redis, kept as long as the session), and the client address in password reset
log lines. Comments, users and items store no client address under any value.

Rate limiting and sign-in lockout always use the whole address, under every
value, because telling clients apart is their whole job. They keep it in Redis
only, as counter keys that expire with their window (a minute to an hour with
the default limits; lockout keys within thirty minutes). Nothing is written to
the database for them.

A site that wants no address on record sets `CLIENT_IP_STORAGE=none` and keeps
its proxy passing the real address in `X-Forwarded-For`; there is no need to
rewrite the header to a constant at the proxy, which would also put every
visitor in one rate-limit budget. An unknown value stops the server at startup.

### Password policy

An administrator holding `administer site` sets the site's password policy at
`/admin/config/people/security`: a minimum length (default 12 characters,
never below 8; counted in characters, not bytes), which character classes a
password must contain (lowercase, uppercase, digit, symbol, each off by
default), and a maximum age in days (0, the default, means no limit). The
policy is enforced everywhere a password is set: registration, a self-service
password change, password reset, account recovery, the admin "Add user" and
"Edit user" forms, the installer, `trovato install` and
`trovato user reset-password`, and every form that sets a password tells the
browser the site's minimum. `trovato generate` keeps its own fixed rule, since
it runs before a site exists to hold a policy. The policy is stored as one
setting, `password_policy`; if it cannot be read, passwords and password sign
ins are refused rather than checked against a weaker rule.

A maximum age runs from when the account's password was last set or changed
(`users.pass_changed`). Only an account with no recorded time, which is every
account whose password was last set before the upgrade that added the
column, is measured from the moment the rule was switched on instead. An
account that has set or changed its password since that upgrade is measured
from that change, so switching the rule on can expire it at once if the
change is older than the maximum age. A password login that finds the
account's password past the maximum age lands on the profile page's password
change form with a notice, whatever page it asked for, and no other page is
reachable until the password is changed (a browser is redirected there; an
API or JSON caller gets a 403). The new password must differ from the
expired one, and setting the same password again by any other path (a reset,
recovery, an administrator, the command line) does not renew its age.

### Rate Limits

Every request is counted against one bucket, chosen by its path and method. A
request that presents no credential is counted per client IP; a signed-in request
(a session cookie or an API token) is counted per user, at the count of the user's
role. Each bucket's default is the request count in the table below; the window is
fixed per bucket, whoever is counted.

A limit is overridden by the environment variable `TROVATO_RATE_LIMIT_<BUCKET>`
or by the site configuration key `rate_limit.<bucket>`, both taking the count
alone. **The environment wins over the stored configuration**, so a limit can
always be changed without reaching into the database. Both are read once at
startup, so a change to the stored value takes effect on the next restart. A
value that is not an integer of at least 1 is ignored with a warning and the
compiled default stands.

| Bucket | Default | Applies to |
|--------|---------|------------|
| `static` | 2000 / minute | Reads under `/static/` and `FILES_URL` (default `/files/`), and `/favicon.ico` |
| `page` | 600 / minute | Page views: a `GET` or `HEAD` outside `/api/` that no bucket above claims |
| `api` | 100 / minute | `/api/` endpoints, and any other request no bucket claims |
| `forms` | 30 / minute | Any other POST |
| `search` | 20 / minute | `/search` and `/api/v1/search` |
| `search_log` | 60 / minute | `POST /api/v1/search/log`, the browser search beacon |
| `search_expand` | 30 / minute | `POST /api/v1/search/expand` |
| `search_summarize` | 10 / minute | `POST /api/v1/search/summarize` |
| `search_followup` | 5 / minute | `POST /api/v1/search/followup` |
| `ai_assist` | 10 / minute | `POST /api/v1/ai/assist`, the writing assistant |
| `login` | 5 / minute | `POST /user/login` |
| `register` | 3 / hour | `POST /user/register` |
| `uploads` | 10 / minute | `/file/upload` and `POST /api/v1/block-editor/upload` |
| `verify_email` | 10 / minute | Email verification token attempts |
| `profile` | 10 / minute | Profile update submissions |
| `password` | 5 / minute | Password change submissions |
| `recovery` | 5 / 15 minutes | Account recovery, per IP and per account |
| `comment` | 4 / minute | Comment writes |
| `data_export` | 1 / hour | Personal-data export downloads |
| `mail` | 100 / hour | Mail a plugin sends through the `mail` host interface. Keyed **per plugin**, not per client, and checked on every path — a request, `tap_cron`, `tap_queue_worker`, `tap_install` — because the mailbox being protected is the site's own. Also bounds `POST /admin/config/site/test-email` per client, which mails the same address. |

Every kernel route that writes a file, sends mail or calls an AI provider has
a named bucket, listed with it in the `SENSITIVE_ROUTES` test in
`crates/kernel/src/middleware/rate_limit.rs`. Some are checked by the route
itself rather than by path: password reset (`recovery` per client and
`reset_mail` per address), account recovery, profile updates, the data export,
and the AI chat and assistant, whose hourly limits are set on their admin
pages. Every AI call is also held to the AI token budget (`/admin/system/ai-budgets`),
where the `anonymous user` role's limit is one site-level cap shared by every
anonymous visitor.

For example, to serve a site whose pages carry an unusual number of assets:

```bash
TROVATO_RATE_LIMIT_STATIC=5000
```

#### Counts by role

A bucket can give the holders of a role their own count, set by the environment
variable `TROVATO_RATE_LIMIT_<BUCKET>__<ROLE>` (two underscores) or the site
configuration key `rate_limit.<bucket>.<role>`, with the same precedence and the
same handling of a bad value as the bucket default. `<role>` is the role's machine name,
lower-cased, with each run of characters other than a letter or a digit written
as one underscore (a machine name is already in that form: `anonymous`,
`authenticated`, `site_editor`; upper-cased in the environment variable). A key naming a role
nobody holds has no effect.

Which count a request gets:

- **No credential** (no session, no `Authorization: Bearer`): the
  `anonymous` count, or the bucket default, per client IP.
- **Signed in**, by cookie or by token: the most generous count among the user's
  roles, every signed-in user holding `authenticated` as well as their own,
  or the bucket default if none of them has one, per user. No role is exempt,
  administrators included.

Before authentication has run, a request that presents a credential is also
counted per client IP at the most generous count the bucket gives anyone, in a
budget of its own. That bounds an address sending tokens that authenticate
nobody without refusing a signed-in user their own count.

For example, 60 API requests a minute for anonymous clients and 300 for any
signed-in user:

```bash
TROVATO_RATE_LIMIT_API__ANONYMOUS=60
TROVATO_RATE_LIMIT_API__AUTHENTICATED=300
```

or, stored in the site configuration:

```text
rate_limit.api.anonymous = 60
rate_limit.api.authenticated = 300
```

`login` and `register` are counted once per request, by the per-IP check, so
`login` admits five attempts a minute from an address and `register` three an
hour.

## 3. Build

```bash
cargo build --release
```

This compiles the kernel binary. Plugin WASM modules ship pre-compiled in
the `plugins/` directory and do not need to be built separately.

## 4. Plugin Selection

Trovato discovers plugins automatically from the `plugins/` directory at
startup. The first time it finds a plugin, it installs it, and enables it when
the plugin's manifest (`plugins/<name>/<name>.info.toml`) says
`default_enabled = true` (a manifest without the line counts as `true`) and
the plugin is not named in `DISABLED_PLUGINS`. Every other plugin is installed
disabled. Later starts never change a plugin's status, so a new default in a
release reaches new installs only.

**To keep a plugin off on first run**, name it in `DISABLED_PLUGINS`, comma
separated, before the first start:

```bash
DISABLED_PLUGINS=trovato_captcha,trovato_spam
```

Once a site is installed, `DISABLED_PLUGINS` changes nothing; manage plugins
at **Plugins** (`/admin/plugins`) or with the CLI:

```bash
# List all plugins and their status
cargo run --release -- plugin list

# Disable a plugin
cargo run --release -- plugin disable some_plugin

# Enable a plugin
cargo run --release -- plugin enable some_plugin
```

What each plugin does, and what it does before anything is configured, is in
[docs/plugins/](docs/plugins/README.md).

### Included Plugins

On for a new site:

| Plugin | Description |
|--------|-------------|
| `trovato_ai` | AI assist on edit forms and AI field rules; does nothing until an AI provider is configured |
| `trovato_audit_log` | Administrative audit trail |
| `trovato_blog` | Blog content type with tags |
| `trovato_captcha` | Cloudflare Turnstile on public forms; inert until `SLOT_FORM_HUMAN_CHECK=plugin:trovato_captcha`, which needs a site key and a secret key |
| `trovato_categories` | Hierarchical categories and tags |
| `trovato_comments` | Threaded comments on content |
| `trovato_config_translation` | Translatable configuration |
| `trovato_content_locking` | Pessimistic content editing locks |
| `trovato_content_translation` | Translatable content fields |
| `trovato_image_styles` | Server-side image derivative generation |
| `trovato_locale` | Interface translation |
| `trovato_media` | Media library and file management |
| `trovato_page_builder` | Visual page composition |
| `trovato_redirects` | URL redirect management |
| `trovato_scheduled_publishing` | Publish/unpublish content on a schedule |
| `trovato_search` | Pagefind browser search index, built at the first cron run |
| `trovato_seo` | Structured data (JSON-LD) on item pages |
| `trovato_spam` | AI comment moderation; with no AI provider, comments keep their normal status |
| `trovato_webhooks` | Outgoing webhook notifications |

Off for a new site:

| Plugin | Description |
|--------|-------------|
| `goose` | Load testing: content types for test runs and their results |
| `trovato_block_editor` | Editor.js block editing for block fields |
| `trovato_book` | Ordered page trees with previous/next/up navigation |
| `trovato_cdn_purge_cloudflare` | Edge cache purge through Cloudflare's API |
| `trovato_cdn_purge_http` | Edge cache purge through a plain HTTP request |
| `trovato_contact` | A contact form for visitors |
| `trovato_doc_ingest` | Converts uploaded documents into a Markdown field ([guide](docs/doc-ingest.md)) |
| `trovato_geo_nominatim` | Geocoding through OpenStreetMap's Nominatim |
| `trovato_groups` | Group pages, memberships and group types |
| `trovato_mail_postmark` | Sends the site's mail through Postmark |
| `trovato_message_twilio` | Sends the site's text messages through Twilio |
| `trovato_oauth2` | OAuth 2.1 authorization server that lets MCP clients connect with only the site's address (requires `JWT_SECRET`); its routes answer 404 while it is off |
| `trovato_oidc_login` | Log in with an external identity provider |
| `trovato_semantic` | Semantic search through item embeddings |
| `trovato_series` | Series navigation with previous/next links |

The `test_*` plugins and the reference plugins (`trovato_field_access_ref`,
`trovato_field_kind_ref`, `trovato_record_ref`, `trovato_recovery_ref`) are off
too; they exist for the test suite and for plugin authors.

Argus, the news-intelligence plugin (RSS and Atom ingest, relevance scoring,
story clustering), is not in this tree: it builds and installs from its own
repository, `jeremyandrews/argus`, as an overlay on a released kernel.

## Update checks

Trovato asks GitHub, at most once a day from cron, whether a newer release exists.

**Exactly what that is:** one outbound HTTPS GET to
`https://api.github.com/repos/jeremyandrews/trovato/releases/latest`, carrying no
site data — no URL, no version, no site identifier, nothing but the request and a
`Trovato/<version>` User-Agent. GitHub learns that an IP address asked about a
public repository. Nothing is sent about the site, and no page render ever makes the
request: the check runs in cron and stores its answer, and the dashboard reads what
was stored.

When the running version is behind, **an administrator** sees a banner on
`/admin`, styled as an alarm when the release announces itself as a security
release (see the release convention in CONTRIBUTING.md). Nobody else sees it: a
visitor and a logged-in non-administrator are never told the site's version, which
is a fingerprinting detail with no upside for them.

**Turning it off.** There are two switches and the environment wins:

- `UPDATE_CHECK=0` in the environment, for a deployment where "no outbound
  requests" is an operational requirement. An air-gapped install should not depend
  on a database row being right.
- A **Check for Trovato releases** checkbox at `/admin/config/site`, for a site that
  simply does not want it.

On by default, which is a deliberate choice rather than an oversight: a site with no
way to learn that a security fix exists is a site that does not get it. The data flow is small
enough to write down in full, which is what the paragraph above is.

## 5. Start the Server

```bash
cargo run --release
```

On first startup, Trovato will:

1. Connect to PostgreSQL and Redis
2. Run database migrations automatically
3. Discover and compile plugins from `plugins/`
4. Run plugin migrations in dependency order
5. Start listening on `http://localhost:PORT`

## 6. Web Installer

Open your browser to `http://localhost:3000`. You will be redirected to
the installation wizard.

**Step 1 &mdash; Welcome:** Confirms PostgreSQL and Redis are connected and
migrations have run.

**Step 2 &mdash; Create Admin Account:** Set your admin username, email
address, and password (minimum 8 characters).

**Step 3 &mdash; Site Configuration:** Set your site name, slogan, and
contact email.

**Step 4 &mdash; Complete:** Installation is finished. Follow the links to
visit your site or the admin dashboard.

**First sign in:** open `/admin` and sign in with the account from step 2. Your
administrator role requires a second factor, so the site takes you to
**Two-factor authentication** first. Type your password, scan the QR code with an
authenticator app (the one in your password manager, or an app such as Google
Authenticator, Microsoft Authenticator or 2FAS on your phone), and type the six
digit code it shows. Save the ten recovery codes the page shows you once, then
follow **I have saved my recovery codes** to the admin pages. From then on you
sign in with your password and a code from the app. To turn the requirement off
for a role, untick **Requires a second factor** on its form at
`/admin/people/roles`.

## 6b. Unattended Install (no browser)

A container stack has nobody to open a browser at the web installer, so
`serve` would sit behind a redirect to `/install` forever and cron would never
run. `trovato install` does the same two steps the web installer does, from
the command line, and is safe to run on every start: it exits 0 and changes
nothing once the site is installed.

```bash
printf '%s\n' "$ADMIN_PASSWORD" | trovato install \
  --admin-user admin --admin-mail admin@example.com --admin-password-stdin \
  --site-name "My Site"
```

A container start command runs it before `serve`:

```bash
trovato install \
  --admin-user admin --admin-mail admin@example.com --admin-password-stdin \
  --site-name "My Site" < /run/secrets/admin-password \
  && trovato serve
```

See [docs/cli-reference.md](docs/cli-reference.md#trovato-install) for every
flag and the matching environment variables, and for passing the password
through a file instead of stdin.

Set `ENCRYPTION_KEY` in the container's environment as well (step 2): `trovato
install` cannot write it, and says so when it is missing.

## 7. Verify

After installation, confirm everything is running:

```bash
# Health check (`/health/live` and `/health/ready` are the probes)
curl http://localhost:3000/health

# Admin dashboard (requires login)
open http://localhost:3000/admin
```

## Subsequent Starts

After the initial install, simply run:

```bash
cargo run --release
```

The installer will not run again. Any new database or plugin migrations
are applied automatically on startup. To see them first, run
`trovato migrate --dry-run`; to roll a release back, start the previous binary
(see [docs/deployment/upgrades.md](docs/deployment/upgrades.md) and the
[command line reference](docs/cli-reference.md)).

## Cron

Cron (the scheduled publishing catch-up sweep, the search index rebuild, temporary file and
session cleanup, plugins' `tap_cron`) runs on its own: the server calls it every
300 seconds with nothing else to set up. No sidecar container, crontab or
systemd timer is needed. Change the interval, or set it to `0` to turn the
built-in scheduler off, on the cron report at `/admin/reports/cron`; the change
applies within a minute, without a restart. `CRON_INTERVAL_SECS` overrides the
setting from the environment.

`POST /cron/<CRON_KEY>` still works, so an existing external caller can stay or
go. Every caller takes the same lock, so two runs never overlap, and the
scheduler skips a turn when cron ran less than an interval ago, so an external
caller does not double the rate.

## Timers

Work due at a known second (an item's publish date, a plugin's own timers)
runs on a timer, not on cron: every server runs a timer scheduler that sleeps
until the next timer is due and fires it at that second, on exactly one server.
It needs nothing set up: it uses the site's Postgres, with `LISTEN`/`NOTIFY` to
wake every server when a timer is set earlier, and reads the table once a
minute when nothing is due. The timers report at `/admin/reports/timers` lists,
pauses, runs and edits them, and holds the throttles; the `TIMER_*` variables
above override those from the environment. A connection pooler in transaction
mode in front of Postgres does not pass `LISTEN`: there a timer set on one
server for earlier than the next one due wakes that server at once, and the
others up to a minute later. See
[docs/plugin-timers.md](docs/plugin-timers.md).

## More Than One Server

Several servers can run one site behind a load balancer, with no sticky
sessions and no extra setting, if they share one Postgres, one Redis, one
file store (a read-write volume for `UPLOADS_DIR`, or an S3 bucket with
`FILE_STORAGE=s3`) and one read-write volume for `PAGEFIND_OUTPUT_DIR`. See
[docs/deployment/multi-server.md](docs/deployment/multi-server.md). On
Kubernetes, migrations run as their own step; see
[docs/deployment/upgrades.md](docs/deployment/upgrades.md).

## Data retention and backups

How long each kind of personal data is kept, the setting behind each, what
deleting an account does to it, and what to do after restoring a backup are in
[docs/deployment/data-retention.md](docs/deployment/data-retention.md).

## Behind a CDN

`EDGE_CACHE_MAX_AGE` and `EDGE_CACHE_S_MAXAGE` (both unset by default, so
nothing changes on upgrade) let anonymous pages be marked
`Cache-Control: public` for a CDN, with a tag header a purge plugin
(`trovato_cdn_purge_http`, `trovato_cdn_purge_cloudflare`) uses to tell the
CDN what changed. See [docs/deployment/cdn.md](docs/deployment/cdn.md).

`PAGE_CACHE_TTL` (seconds, unset or `0` is off, at most `86400`) keeps rendered
anonymous pages in Redis and serves them to every server until a write that
changed one is recorded, or the time runs out; a write is applied within about
a second. The same Redis holds sessions: size `maxmemory` for both.

## Configuration Export/Import

Trovato supports exporting and importing site configuration as YAML files:

```bash
# Export all config to ./config/
cargo run --release -- config export

# Import config from ./config/
cargo run --release -- config import

# Dry-run import (validate without writing)
cargo run --release -- config import --dry-run
```

## Troubleshooting

**Server fails to start with "failed to initialize application state":**
Check that PostgreSQL and Redis are running and your `DATABASE_URL` and
`REDIS_URL` are correct. Look at the full error chain in the log output
for specifics.

**Plugin fails to load:**
Each plugin requires a `{name}.wasm` file matching the `name` field in
its `{name}.info.toml`. Verify the WASM file exists and is named
correctly:

```bash
ls plugins/trovato_blog/blog.wasm          # should exist
ls plugins/trovato_blog/blog.info.toml     # should exist
```

**OAuth2 not working:**
The OAuth2 plugin requires `JWT_SECRET` to be set in your `.env` with a
value of at least 32 bytes. Without it, the plugin silently skips
initialization.

**Template rendering errors:**
Ensure `TEMPLATES_DIR` points to the `templates/` directory at the
project root. If running from a different working directory, set the
absolute path.
