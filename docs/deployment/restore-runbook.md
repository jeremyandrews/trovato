# Restoring a site from its backups

For the hosting on AWS ([deploy/aws](../../deploy/aws/README.md)). What is
backed up, and why it is done this way, is decision 10 of the
[design](../design/production-hosting.md#10-backups-and-restore).

| Target | |
|---|---|
| Recovery point: how much can be lost | 5 minutes of writes |
| Recovery time: how long it takes | 60 minutes to a working copy; the drill measures it every month |

First, which of these is it?

| What happened | Go to |
|---|---|
| Something was deleted or changed by mistake, or a migration broke the data | [One site, back to a moment](#one-site-back-to-a-moment) |
| Only files are missing or wrong | [Files only](#files-only) |
| The database instance is gone and does not come back | [The whole database instance](#the-whole-database-instance) |
| All of Milan is gone | [The region](#the-region) |
| The monthly drill's email | [When the drill fails](#when-the-drill-fails) |

One deleted item is rarely worth a restore: its past revisions and the trash,
where a site has one, are quicker, and a restore takes every later change of
the whole site back with it.

Every block below runs in one shell, from the root of a checkout, on a
machine set up as in the README's section 1. The SQL runs in a pod, so no
`psql` is needed there.

```sh
aws sso login --profile trovato-prod
export AWS_PROFILE=trovato-prod AWS_REGION=eu-south-1 AWS_PAGER=""
kubectl config use-context trovato
SITE=network                       # the site to restore
json="$(tofu -chdir=deploy/aws/envs/eu-south-1-prod output -var-file=../../state.tfvars -json install)"
out() { jq -r "$1" <<<"$json"; }
```

## One site, back to a moment

The other sites on the instance are not touched. Pages in Cloudflare's cache
keep being served; everything else of this site is down from step 2 to step 7.

**1. Choose the moment and make the copy.** UTC, just before the damage. While
this runs (10 to 40 minutes) the site can stay up.

```sh
AT=2026-12-24T09:30:00Z
COPY="restore-$(date +%Y%m%d%H%M)"   # never drill-*: the drill deletes those
aws rds restore-db-instance-to-point-in-time \
  --source-db-instance-identifier "$(out .drills.db_identifier)" \
  --target-db-instance-identifier "$COPY" --restore-time "$AT" \
  --db-instance-class db.t4g.medium --no-multi-az --no-publicly-accessible \
  --db-subnet-group-name "$(out .drills.db_subnet_group)" \
  --vpc-security-group-ids "$(out .drills.db_security_group)" \
  --db-parameter-group-name "$(out .drills.db_parameter_group)" >/dev/null
aws rds wait db-instance-available --db-instance-identifier "$COPY"
COPY_HOST="$(aws rds describe-db-instances --db-instance-identifier "$COPY" --query 'DBInstances[0].Endpoint.Address' --output text)"
LIVE_HOST="$(out .database_address)"
```

**2. Stop the site.** Nothing may write while the data is replaced. With zero
servers the autoscaler leaves it at zero.

```sh
IMAGE="$(kubectl -n $SITE get deployment trovato -o jsonpath='{.spec.template.spec.containers[0].image}')"
kubectl -n $SITE patch cronjob trovato-cron -p '{"spec":{"suspend":true}}'   # a hosted site only
kubectl -n $SITE scale deployment/trovato --replicas=0
kubectl -n $SITE wait --for=delete pod -l app.kubernetes.io/component=server --timeout=3m
```

**3. Open a pod with `psql`,** `pg_dump` and the site's own database role. It
is the restore drill's Job with nothing to do; it ends by itself after four
hours. It has the credentials of the site the drills are set up for: for
another site, run `deploy/aws/scripts/setup-drills.sh $SITE` first (and again
with the usual site afterwards).

```sh
kubectl -n trovato-drill create job hands --from=cronjob/restore-drill --dry-run=client -o json |
  jq 'del(.spec.template.spec.initContainers) | .spec.template.spec.containers[0].command = ["sleep", "14400"]' |
  kubectl apply -f -
kubectl -n trovato-drill wait --for=condition=Ready pod -l batch.kubernetes.io/job-name=hands --timeout=10m
hands() { kubectl -n trovato-drill exec -i job/hands -c drill -- env PGSSLMODE=verify-full PGSSLROOTCERT=/etc/rds-ca/ca.pem COPY_HOST="$COPY_HOST" LIVE_HOST="$LIVE_HOST" bash -euc "$1"; }
```

**4. Replace the data.** First three dumps, kept until you are sure: the copy
at the chosen moment, the site as it is now, and its erasure ledger, the list
of accounts deleted since, which must stay deleted.

```sh
hands '
  pg_dump -h "$COPY_HOST" -d "$DB_NAME" -Fc --no-owner --no-acl -f /tmp/then.dump
  pg_dump -h "$LIVE_HOST" -d "$DB_NAME" -Fc --no-owner --no-acl -f /tmp/now.dump
  pg_dump -h "$LIVE_HOST" -d "$DB_NAME" -Fc --data-only -t erased_account -f /tmp/erased.dump
  ls -l /tmp/*.dump'
kubectl -n trovato-drill cp -c drill "$(kubectl -n trovato-drill get pod -l batch.kubernetes.io/job-name=hands -o jsonpath='{.items[0].metadata.name}'):/tmp/now.dump" "./$SITE-before-restore.dump"
```

Look at the sizes: `then.dump` must not be empty. The copy on your machine
holds the site's personal data: delete it when you are done. Then:

```sh
hands '
  export PGHOST="$LIVE_HOST" PGDATABASE="$DB_NAME" PGOPTIONS="-c client_min_messages=warning"
  psql -Xq -v ON_ERROR_STOP=1 -c "DROP SCHEMA public CASCADE" -c "CREATE SCHEMA public"
  pg_restore -d "$DB_NAME" --no-owner --no-acl --exit-on-error /tmp/then.dump
  psql -Xq -v ON_ERROR_STOP=1 -c "TRUNCATE erased_account"
  pg_restore -d "$DB_NAME" --data-only --exit-on-error /tmp/erased.dump
  psql -Xq -v ON_ERROR_STOP=1 \
    -c "DELETE FROM mail_outbox WHERE status IN (\$\$queued\$\$, \$\$sending\$\$)" \
    -c "DELETE FROM message_outbox WHERE status IN (\$\$queued\$\$, \$\$sending\$\$)"
  psql -XAt -c "SELECT count(*) || \$\$ items\$\$ FROM item"
  echo restored'
```

(The last deletes keep mail that was already sent from being sent again.) If
it stops before `restored`, run the block again: it starts from the dumps. To
give up and go back, run it with `/tmp/now.dump` in place of `/tmp/then.dump`.

**5. The files, to the same moment.** Files deleted since come back, files
changed since get their old content, and files the restored database does not
know are deleted. Every step only adds a version, so nothing is lost for good
for 90 days. Look at the dry run first.

```sh
BUCKET="$(out ".sites[\"$SITE\"].bucket")"
hands 'psql -XAtq -h "$LIVE_HOST" -d "$DB_NAME" -c "SELECT substr(uri, 9) FROM (SELECT uri FROM file_managed UNION SELECT uri FROM site_static_file) f WHERE uri LIKE \$\$local://%\$\$"' >names.txt
wc -l names.txt
deploy/aws/scripts/restore-files.sh --from "$BUCKET" --in-place --at "$AT" --names names.txt --dry-run
deploy/aws/scripts/restore-files.sh --from "$BUCKET" --in-place --at "$AT" --names names.txt
rm names.txt
```

It names each file it could not find and then exits 3; the rest is in place.

**6. Start the site** on the image that fits: the same one, or, after a bad
migration, the release before it (the annotation `trovato.io/previous-image`
names it). The finished migration Jobs go first, or the migrations this older
data needs would be taken for done.

```sh
kubectl -n $SITE delete job -l app.kubernetes.io/component=migrate
deploy/aws/scripts/deploy.sh $SITE "$IMAGE"
kubectl -n $SITE scale deployment/trovato --replicas="$(out .web_replicas.min)"
kubectl -n $SITE rollout status deployment/trovato --timeout=15m
kubectl -n $SITE exec deploy/trovato -- ./trovato user replay-erasures
kubectl -n $SITE exec deploy/trovato -- ./trovato cache clear
```

`replay-erasures` deletes again every account that was deleted after the
moment. It is not optional ([data retention](data-retention.md#backups)).

**7. Check, and open.** The front page, signing in, an upload, the thing that
was broken. Then turn cron back on and purge Cloudflare's cache for the site
(Caching, Configuration, Purge Everything):

```sh
curl -fsS "https://$(out ".sites[\"$SITE\"] | .hosted.network_host // .hostnames[0]")/health/ready"
kubectl -n $SITE patch cronjob trovato-cron -p '{"spec":{"suspend":false}}'
```

**8. Clean up,** once you are sure, the same day: the copy costs money.

```sh
kubectl -n trovato-drill delete job hands
aws rds delete-db-instance --db-instance-identifier "$COPY" --skip-final-snapshot --delete-automated-backups
rm -f "./$SITE-before-restore.dump"
```

Deleting a database instance pages both admins. That is expected: say so.

## Files only

Files from the bucket's own versions, to what they were at a moment, for the
files the database names today: steps 3 and 5 above, with
`LIVE_HOST="$(out .database_address)"` and any `COPY_HOST`. The site can stay
up, but an upload made after the moment is deleted with its row left behind,
so choose the moment close to the damage, and read the dry run's `would
delete` lines.

If the bucket itself is lost, `tofu apply` makes it again, empty, and the
files come from the copy in Frankfurt:

```sh
deploy/aws/scripts/restore-files.sh --from "$(out ".sites[\"$SITE\"].replica_bucket")" --to "$BUCKET" --at "$(date -u +%Y-%m-%dT%H:%M:%SZ)" --names names.txt
```

## The whole database instance

A failed machine heals by itself: awake, the standby takes over in one to two
minutes; asleep, RDS replaces the machine. Come here only when
`aws rds describe-db-instances` has shown the instance as not available for an
hour, or AWS says its storage or zone is lost.

**1. Restore it beside the old one,** to the latest moment there is:

```sh
OLD="$(out .drills.db_identifier)"
aws rds restore-db-instance-to-point-in-time \
  --source-db-instance-identifier "$OLD" --target-db-instance-identifier "$OLD-new" \
  --use-latest-restorable-time --db-instance-class db.t4g.medium --multi-az --no-publicly-accessible \
  --db-subnet-group-name "$(out .drills.db_subnet_group)" \
  --vpc-security-group-ids "$(out .drills.db_security_group)" \
  --db-parameter-group-name "$(out .drills.db_parameter_group)" --deletion-protection >/dev/null
aws rds wait db-instance-available --db-instance-identifier "$OLD-new"
```

(Asleep, use `db.t4g.small` and `--no-multi-az`, or the next apply changes it.)

**2. Give it the old name,** so that every address, secret and backup plan
fits. A rename restarts the instance, and the new address can take 10 minutes
(https://docs.aws.amazon.com/AmazonRDS/latest/UserGuide/USER_RenameInstance.html).
The old instance is kept, under another name.

```sh
aws rds modify-db-instance --db-instance-identifier "$OLD" --new-db-instance-identifier "$OLD-lost" --apply-immediately >/dev/null
until aws rds describe-db-instances --db-instance-identifier "$OLD-lost" >/dev/null 2>&1; do sleep 15; done
aws rds modify-db-instance --db-instance-identifier "$OLD-new" --new-db-instance-identifier "$OLD" --apply-immediately >/dev/null
until aws rds describe-db-instances --db-instance-identifier "$OLD" >/dev/null 2>&1; do sleep 15; done
aws rds wait db-instance-available --db-instance-identifier "$OLD"
```

If the old instance cannot be renamed because it is not available, leave the
names as they are: set `identifier = "trovato-new"` in
`deploy/aws/modules/database/main.tf`, do step 3 with `OLD="$OLD-new"`, then
render and apply each site again (README, Adding a site), which gives the
servers the new address.

The sites' passwords are inside the database, so the servers connect by
themselves as soon as the address answers. For each site, run `trovato user
replay-erasures` as in step 6 above (an account deleted in the lost minutes
cannot be known; say so if someone asked for it), and look for files uploaded
in the lost minutes with step 5's dry run.

**3. Tell tofu,** so the next plan does not fight it:

```sh
cd deploy/aws/envs/eu-south-1-prod
tofu state rm 'module.install.module.database.aws_db_instance.this'
tofu import -var-file=../../state.tfvars 'module.install.module.database.aws_db_instance.this' "$OLD"
tofu plan -var-file=../../state.tfvars     # updates in place only; the master password goes back to Secrets Manager
tofu apply -var-file=../../state.tfvars
cd ../../../..
deploy/aws/scripts/platform.sh             # the master secret has a new name
```

Stop if the plan wants to replace the database.

## The region

Up to 24 hours of writes are lost, and it takes hours: weigh it against
waiting. AWS restores a region far more often than it loses one. Nothing here
has been practised; the monthly drill covers the two sections above.

1. Copy `deploy/aws/envs/eu-south-1-prod` to `envs/eu-central-1-prod` with the
   region changed, and follow the README from section 2, step 7 to step 9,
   stopping before `add-site.sh`.
2. The last daily copy of the database is in the vault `trovato-copy`:

   ```sh
   aws backup list-recovery-points-by-backup-vault --region eu-central-1 --backup-vault-name trovato-copy \
     --query 'sort_by(RecoveryPoints, &CreationDate)[-1].[RecoveryPointArn,CreationDate]' --output text
   ```

   In the console (Frankfurt, AWS Backup, Vaults, `trovato-copy`), Restore it
   as an instance `trovato-new` in the new network, then give it the name
   `trovato` as in [step 2](#the-whole-database-instance) above.
3. Run `add-site.sh` for each site. The files: `restore-files.sh --from
   <the site's replica bucket> --to <the new bucket>` with the moment of the
   recovery point.
4. `trovato user replay-erasures` for each site, then point the host names at
   the new load balancer in Cloudflare.

Going back to Milan later is a move of its own, never a switch back: what was
written in Frankfurt exists only there.

## When the drill fails

The drill restores a copy, so a failure says nothing about the site, which
is up. It says that a real restore might not work: look within the week, and
run it again before the month is over. No one is paged.

```sh
kubectl --context trovato -n trovato-drill get jobs
kubectl --context trovato -n trovato-drill logs job/<name> -c drill
```

| The log says | What to do |
|---|---|
| `recovery point: ... s ago` failed | The automated backups lag. RDS console, the instance, Maintenance and backups: is backup on, is the latest restorable time moving? This one matters most |
| `the copy was back within 3600 s` failed | The database has grown. Compare with earlier months; the targets above may have to change |
| `trovato migrate --status` failed | The image that serves is behind or ahead of the schema: was a deploy left half done? |
| `missing: files/...` | The database names a file the bucket has no version of at that moment. Does the site itself serve it? |
| `every stored file has a row` failed | A bug in the restore: such a file would be served to anyone. Fix it before restoring for real |
| `the restored instance is not available` | Usually a limit or an outage: run it again tomorrow |
| `something the drill made is still there` | Delete it, below |

Run it again with `deploy/aws/scripts/run-drill.sh restore`. The next run
deletes what an earlier one left; by hand it is:

```sh
aws rds describe-db-instances --query "DBInstances[?starts_with(DBInstanceIdentifier, 'drill-')].DBInstanceIdentifier" --output text
aws rds delete-db-instance --db-instance-identifier drill-... --skip-final-snapshot --delete-automated-backups   # pages: an admin deleted a database
aws s3 rm "s3://$(out .drills.bucket)" --recursive
```
