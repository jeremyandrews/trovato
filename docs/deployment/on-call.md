# On call: what pages, what to do, what can wait

For the two admins of the hosted platform on AWS (`deploy/aws/`). Nothing here
is for a self hosted install. The design is decision 11 of
[production-hosting.md](../design/production-hosting.md); the rules are
`deploy/aws/observability/rules.yaml`, and each links to its heading below.

**The rule:** a phone rings only for something that does not heal itself and
has already lasted ten minutes, or for someone breaking in. All else is an
email that can wait until the morning. If a page turns out to have healed itself, the
rule is wrong: change the rule.

| Reaches you as | For |
|---|---|
| **Page**: Pushover, every minute until you acknowledge it, through quiet hours | the five alerts under [Pages](#pages), the database's disk full, and [security](#security-pages) |
| **Daytime**: Pushover at normal priority, which keeps quiet hours | backups missing, point in time recovery off |
| **Morning**: email | everything else |

## When a page comes

1. Acknowledge it in Pushover. It stops repeating.
2. Look at the status page (`https://status.trovato.site`). It says what visitors
   see. With Cloudflare's DNS down, look at its repository, which has the same table
   and is on GitHub alone: `https://github.com/trovato-status/trovato-status.github.io`.
3. Find the alert below and do what it says.
4. Took longer than a few minutes? Say so on the status page: open the
   incident's issue in the status repository and write one line.

First commands, for any of the first five pages (another site than `network`? The
page names it: put it after `-n`):

```sh
aws sso login --profile trovato-prod        # does not work? Break glass, below
export AWS_PROFILE=trovato-prod
kubectl --context trovato -n network get pods -o wide
kubectl --context trovato -n network logs deployment/trovato --since=15m --tail=100
aws rds describe-db-instances --db-instance-identifier trovato --query 'DBInstances[0].DBInstanceStatus'
aws health describe-events --region us-east-1 2>/dev/null || open https://health.aws.amazon.com/health/status
```

A deploy in the last hour? Roll it back first, ask why later:

```sh
deploy/aws/scripts/rollback.sh network
```

## Pages

### WritesFailing

More than 7% of the saves and admin pages of the last hour ended in an error,
and still do. Readers of cached pages see nothing.

1. A deploy just before: roll back (above).
2. `kubectl ... logs` names the cause. "pool timed out" or "connection
   refused" is the database: see its status. `available` with errors: `aws rds
   reboot-db-instance --db-instance-identifier trovato --force-failover` moves
   it to the standby, 60 to 120 seconds.
3. "the file store ... is not usable" is the bucket: see WriteProbeFailing.

### WriteProbeFailing

No server has been able to write to one store for ten minutes. The alert names
it, `database` or `files`, whether or not a visitor tried. This and OneServerCannotWrite
need a kernel with the write probe (pull request 808): on an older one they never fire.

- `database`: as WritesFailing. Status `storage-full` in `describe-db-instances`:
  raise it, `aws rds modify-db-instance --db-instance-identifier trovato
  --max-allocated-storage 400 --allocated-storage 250 --apply-immediately`, then
  the same numbers in `deploy/aws/modules/database/variables.tf`.
- `files`: the servers' log has the reason beside "write probe failed". "denied"
  is a changed bucket policy, key policy or role: CloudTrail says who, and
  `tofu -chdir=deploy/aws/envs/eu-south-1-prod plan -var-file=../../state.tfvars`
  shows the difference; apply it. No answer at all is S3 in the region: wait,
  and write it on the status page.

### SiteDown

Not one of the site's servers has been ready for ten minutes. The other sites may
be fine.

1. A deploy just before: roll back (above, with the site's name).
2. `kubectl ... describe pods` and the log. "Pending" is no room: look at the
   nodes. "ImagePullBackOff" is a missing image. Running and not ready is Postgres
   or Redis: as WritesFailing.

### OriginDown

From two cities, the load balancer has not answered `/health/ready` for ten
minutes, or its certificate does not verify.

1. `kubectl ... get pods`: none ready? Their log says why; readiness fails when
   Postgres or Redis does.
2. Pods ready and still no answer: `kubectl --context trovato -n network
   describe ingress` shows the load balancer's events.
3. The certificate: `aws acm list-certificates --region eu-south-1`. An expired
   one means its DNS validation record is gone: put it back in Cloudflare.
4. A whole region down is nothing you can hurry. Decide in the
   morning, or after four hours, whether to restore in Frankfurt
   ([restore-runbook.md](restore-runbook.md)).

### DnsFailing

The site's name has not resolved for ten minutes, and the site does not answer
through Cloudflare: the record or the domain is
gone, or Cloudflare's DNS is down (https://www.cloudflarestatus.com/: then wait).
Otherwise look at the zone in Cloudflare, then at the domain's expiry at the
registrar.

### Database disk full

From AWS, `trovato-page-database-disk-full`: under 5% free and RDS did not make
it larger. Raise it as under WriteProbeFailing. RDS changes a disk at most once
in six hours, so give it room.

### Security pages

Each names who, what and from where. **Was it you or the other admin, just
now?** Ask by phone, not by the account's own mail. If yes, note it and stop. If
not, treat it as a breach:

1. Cut the session: IAM Identity Center, Users, the person, Active sessions,
   delete all; and disable the user. For an IAM key: deactivate it. Their
   break-glass file still works after that: end it with `kubectl --context
   trovato -n trovato-break-glass delete serviceaccount admin-<name>`.
2. For a role: IAM, Roles, the role, Revoke sessions.
3. Identity Center itself changed (its source, or someone's MFA device): sign in
   with the management account's root and undo it before anything else.
4. Look at what they did: CloudTrail in the log archive account, which nobody in
   production can change.
5. Rotate what they could read: the site's keys, the mail token
   (`rotate-postmark-token.sh`), the break-glass files.

A root sign-in pages both of you by design: say in the page's thread that it was
you. The use of a break-glass file pages nobody, since AWS does not see it; the
cluster's audit log keeps it (CloudWatch, `/aws/eks/trovato/cluster`, user
`system:serviceaccount:trovato-break-glass:admin-<name>`).

## Daytime

**Backups missing**: no backup finished in 48 hours. AWS Backup, Jobs, says why.
Run one now from the console ("Create on-demand backup", the database, vault
`trovato`). In its first two days a new install says this once.

**Point in time recovery off**: someone set the database's backup retention to 0.
Put it back at once with `tofu apply`: until then there is no going back to a
minute ago.

## Morning items

Read them with coffee. One email per alert, again once a day while it lasts.

### CloudflareFailing

The site answers at its origin and not through Cloudflare. Nothing to fix here:
https://www.cloudflarestatus.com/, and a line on the status page. Not Cloudflare's
trouble? Then a rule or a record in our zone changed.

### WritesFailingSlowly

3% of writes over six hours. The log has the error; usually one form or one
plugin. Fix it like any bug.

### WritesSlow

Of the saves and admin pages of the last six hours, fewer than 95% answered
within a second, and at least twenty did not. It counts what a person waits for:
every POST, PUT, PATCH and DELETE, and every page under `/admin`. The call that
runs cron is not in it (that is [CronFailing](#cronfailing)), so this email means
that people waited.

Which pages: in Grafana, Explore, each site's pages by the share that answered
within a second, the worst first. Read the site the email names:

```promql
sort(
  sum by (site, path) (increase(http_request_duration_seconds_bucket{slo="write",le!="+Inf"}[6h]))
    / (sum by (site, path) (increase(http_request_duration_seconds_bucket{slo="write",le="+Inf"}[6h])) > 0)
)
```

Then the log says where the time of such a request went: the database, a plugin or
the page itself. Look for a slow query in RDS Performance Insights too.

```sh
kubectl --context trovato -n network logs deployment/trovato --all-pods --since=6h | grep "slow request"
```

**A slow cron run** takes the database from the people who save meanwhile, so look
at those as well:

```sh
kubectl --context trovato -n network logs deployment/trovato --all-pods --since=6h | grep "cron completed" \
  | grep slowest | sed 's|tasks.*slowest|slowest|'
```

A run over a second names its slowest steps, at most five, the slowest first, each
with its milliseconds:

```text
cron completed duration_ms=1339 slowest=tap_cron (calls: 33): 483 ms, sweep_stale_derivatives: 353 ms, audit_rows_placed: 112 ms, backfill_accessibility_scan: 52 ms, tap_cron:trovato_scheduled_publishing@0193a5a0-0001-7000-8000-000000000001: 37 ms
```

- A name alone (`cleanup_expired_sessions`) is a step of the kernel. Search
  `crates/kernel/src/cron/mod.rs` for it.
- `tap_cron (calls: 33)` is all the plugins' work of the run together.
- `tap_cron:<plugin>@<site id>` is one plugin's part of it for one site, by the site's
  id. The same plugin with many ids is the plugin; many plugins with one id is
  that site.
- The steps do not add up to the run: only the slowest are named, and a plugin's
  part is also in `tap_cron`.

Nothing printed? Run it again without `grep slowest`. Lines there, about one a
minute, mean that no run whose log is kept took over a second. No lines mean that
cron does not finish, or that the log of those hours is gone with its pod. A
kernel older than this field never prints it: look at `duration_ms`.

The same step in most of the lines is a bug to report, with one of the lines. A
different one each time points at something the steps share. A step's time holds
its waits for the database, Valkey, the file store and the network alike, so check
RDS Performance Insights before you blame the database.

### CronFailing

More than 3% of the calls that run cron in the last six hours ended in an error,
and still do; or none has succeeded for half an hour. Pages and saves go on.
Mail, scheduled publishing, imports and clean up wait until cron runs again, and
then catch up by themselves.

```sh
kubectl --context trovato -n network get cronjob,jobs
kubectl --context trovato -n network logs deployment/trovato --all-pods --since=1h | grep -i cron
```

- The newest job has no pod, or its pod does not start: `kubectl --context trovato
  -n network describe job <name>` says why.
- The call answers 403: the key in the job's secret is not the site's. Run
  `deploy.sh` again.
- It answers 500: the log has the error.

### OneServerCannotWrite

One server is broken and the others are not: delete its pod
(`kubectl -n network delete pod <name>`); the next one starts elsewhere.

### ServerRestarted

`kubectl -n <namespace> describe pod` gives the reason under "Last State". Once is
nothing; each day at the same hour is a leak.

### ServersMissing

A Deployment has fewer servers than it asks for: usually no node could be made
(`kubectl get events -A | grep -i nodeclaim`), or a release that does not start.

### ServersAtMaximum

The most servers allowed, for an hour. A crawler, or growth: raise
`web_max_replicas` in `modules/install/profiles.tf`, which also needs database
connections.

### NodeNotReady

Auto Mode replaces a broken node itself; this one is a quarter of an hour late.
`kubectl delete nodeclaim <name>` hurries it.

### JobNotRunning

A drill's job, or the one that ends old break-glass tokens, has not finished for too
long: its image does not pull, or a secret is missing. `kubectl -n <namespace> describe
job` on the newest one says which. For a drill, run `setup-drills.sh` again.

### CertificateExpires

ACM renews by itself 60 days ahead, so under 21 days its validation record is
missing in Cloudflare. Put it back.

### MetricsMissing

Nothing from the servers of a site, or of all, reaches Grafana: a site that is down
still pages, a failing write does not. `kubectl -n trovato-observability logs
deployment/alloy`. All sites: most often Grafana's token expired. One: it was added,
or its `METRICS_TOKEN` changed, and `setup-observability.sh` was not run since.

### ChecksMissing

An outside check stopped reporting: Grafana Cloud, Synthetics. Past the free tier's
100,000 runs a month they stop.

**From AWS**, by email: a database or Valkey failover that finished, a failed
backup or copy job (the next day's tries again), Valkey empty or nearly full, the
disk under 20%, files not copied to Frankfurt, a medium GuardDuty finding, an
operator's own changes, and a failed monthly drill, which has already undone what it
did (`deploy/aws/README.md`, The drills). On the first Thursday of a month
the failover drill causes one of each: those emails are the drill.

## Break glass

When Identity Center, STS or the console do not work, deploy and roll back with your
break-glass file from the password manager:

```sh
export KUBECONFIG="$HOME/break-glass"     # the file, saved there for now, mode 600
deploy/aws/scripts/rollback.sh network
kubectl --context trovato -n network logs deployment/trovato --tail=50
rm "$HOME/break-glass"; unset KUBECONFIG
```

It works from the admins' networks only (`admin_cidrs`), and it can deploy, roll back
and look, in the sites' namespaces, nothing else. Any other way in is in
`deploy/aws/README.md`, Break glass.

## Every month, each admin

1. A new break-glass file; the old one stops working after 30 days:

   ```sh
   deploy/aws/scripts/break-glass.sh jeremy "$HOME/break-glass"
   ```

   Put its content in your password manager, then `rm "$HOME/break-glass"`.
2. Read the two drills' results (`deploy/aws/README.md`, The drills).

## Every quarter, each admin

1. Roll scratch back and forward with nothing but your break-glass file.
2. Send yourself a page: Grafana, Alerting, Contact points, `page`, Test. It must ring
   through your phone's quiet hours.
3. `aws sns publish --topic-arn arn:aws:sns:eu-south-1:PROD_ACCOUNT_ID:trovato-page
   --message test` must ring too.

## Leaving

An admin who leaves: take them out of `admins`, `page_emails`, `morning_emails` and
`day_emails` and apply each environment, end their break-glass file (Security pages,
step 1), and take their key out of `TF_VAR_pushover_user_keys`
(`deploy/aws/README.md`, Alerts, step 5).

## Joining: confirm your subscriptions so a link cannot end them

AWS mails a confirmation for each topic (page and morning in three regions, daytime in Milan).
**Do not click its link.** Every later mail carries an unsubscribe link that works for
whoever has the mail, with no sign-in, unless the subscription was confirmed with
`AuthenticateOnUnsubscribe=true`
(https://docs.aws.amazon.com/sns/latest/api/API_ConfirmSubscription.html), which the link
cannot do. Copy the link's address instead; it holds `TopicArn` and `Token`:

```sh
export AWS_PROFILE=trovato-prod
aws sns confirm-subscription --authenticate-on-unsubscribe true \
  --region eu-south-1 --topic-arn arn:aws:sns:eu-south-1:PROD_ACCOUNT_ID:trovato-page \
  --token 2336412f37...
```

`--region` is the topic's own. The page topics' mail is in the mailbox that forwards to
Pushover, and in the notification. Check, for each of the three regions, that every
subscription says `true`:

```sh
for region in eu-south-1 eu-central-1 us-east-1; do
  aws sns list-subscriptions --region "$region" --query 'Subscriptions[].SubscriptionArn' --output text | tr '\t' '\n' |
    while read -r arn; do aws sns get-subscription-attributes --region "$region" --subscription-arn "$arn" \
      --query 'Attributes.[TopicArn,Endpoint,ConfirmationWasAuthenticated]' --output text; done
done
```

A `PendingConfirmation` in the first list is a mail nobody confirmed; its link lasts three
days, after which `tofu apply` sends a new one once the old subscription is gone. One that
says `false` was confirmed by its link: `aws sns unsubscribe` it (which pages: that is
you), apply, and confirm the new mail as above.
