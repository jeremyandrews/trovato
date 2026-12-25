New setting `WRITE_PROBE` (off by default): each server writes, reads back and
deletes a row and a file every minute and reports the result on `/metrics` as
`trovato_write_probe_ok`.
Alerts for production on AWS, as code: `deploy/aws/observability/` (rules, outside
checks, Pushover) and `deploy/aws/modules/observability` (database, backups,
Valkey, file copies). A phone rings only for an outage of ten minutes, a full
database disk or a break in; the rest is a morning mail.
New guide for whoever is on call: `docs/deployment/on-call.md`.
A break-glass file (`deploy/aws/scripts/break-glass.sh`) deploys and rolls back
with no AWS session; its token lives 30 days.
Releases are also copied to ECR, with a builder image that builds one while
crates.io or GitHub is down.
A namespace on the cluster can read secrets as its own AWS role only, and changes
to Identity Center's directory and to the cluster's identity providers alert.
Settings for a status page outside AWS and Cloudflare.
