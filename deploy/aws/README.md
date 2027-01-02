# The Trovato hosting network on AWS

Everything needed to run Trovato sites on AWS: one region install (Milan,
`eu-south-1`, with copies in Frankfurt), built by OpenTofu and run with
`kubectl`. Why each piece is the way it is: `docs/design/production-hosting.md`
(the design doc). This file is how: every command is literal, run from the root
of a checkout of this repository unless it says otherwise.

**Nothing here has been applied to a real AWS account yet.** CI validates it
(`scripts/ci-infra-check.sh`), and parts were proved locally (the design doc's
"Tests (part 2)"). Apply the scratch environment first ("The scratch
environment", below) and read every plan before typing `yes`.

Contents:

1. Before you start
2. Bootstrap from a new account (steps 1 to 10)
3. Adding a site
4. Deploying and rolling back
5. Sleeping and waking the platform
6. Moving billing to a company
7. Mail, and rotating its token
8. Updating Cloudflare's ranges
9. Building when an upstream is down
10. Upgrading Kubernetes
11. Making the API private
12. The scratch environment
13. Break glass
14. The drills
15. Alerts
16. The status page
17. Releases in our own registry

What to do when an alert comes: `docs/deployment/on-call.md`.

What is where:

| Path | What |
|---|---|
| `bootstrap/` | The state bucket and its KMS key, in the management account |
| `envs/management/` | The organization, its accounts, the guardrail policy, Identity Center, the budget |
| `envs/log-archive/` | The organization trail and GitHub's audit log, under Object Lock, in Frankfurt |
| `envs/eu-south-1-prod/` | The production install: `terraform.tfvars` (the sites), `profile.auto.tfvars` (launch or sleep) |
| `envs/scratch/` | A throwaway copy of production in its own account |
| `modules/` | What the environments are made of; `modules/install` is one region install |
| `kubernetes/platform/` | Once per cluster: node pool, load balancer class, External Secrets |
| `kubernetes/site/` | One site's manifests, as templates |
| `kubernetes/dba/` | The job that makes a site's database and roles |
| `kubernetes/drills/` | The two monthly drills: their namespace, rights and CronJobs, as templates |
| `kubernetes/observability/` | The metrics collector, as templates |
| `observability/` | What Grafana Cloud holds: the alert rules, the outside checks, who is told; and the status page's settings |
| `ops/Dockerfile` | The image the drills run from |
| `mail-transport.json` | The sites that do not mail through Postmark's shared token by default (section 7) |
| `plugin-overrides.json` | The plugins each site's image brings under a name the kernel keeps, for `PLUGIN_OVERRIDES` ([A hosted network](#a-hosted-network)) |
| `sites/<site>/` | Each site's rendered manifests, committed (no secret is in them) |
| `scripts/` | `platform.sh`, `init-secrets.sh`, `add-site.sh`, `render-site.sh`, `deploy.sh`, `rollback.sh`, `set-profile.sh`, `mail-setup.sh`, `rotate-postmark-token.sh`, `setup-drills.sh`, `run-drill.sh` and the drills themselves, `setup-observability.sh`, `break-glass.sh`, `work-pod.sh` |

## 1. Before you start

On the machine you apply from (macOS or Linux):

| Tool | Version | Check |
|---|---|---|
| OpenTofu | 1.13 (CI uses 1.13.10) | `tofu version` |
| AWS CLI | 2.x | `aws --version` |
| kubectl | within one minor of the cluster (1.35) | `kubectl version --client` |
| Helm | 3.x | `helm version` |
| jq, curl, openssl, awk, perl (with Digest::SHA, in every Perl since 5.10), git | any recent | `jq --version` |

For the checks CI runs (optional locally): Docker, tflint, kubeconform and
shellcheck; then `./scripts/ci-infra-check.sh`.

You also need:

- a hardware security key for each admin (two admins at least, decision 8);
- a Pushover account and app for each admin (https://pushover.net), with an
  email alias set to **emergency priority**, and a mail address of their own
  that forwards to it (section 15, step 1). These forwarding addresses, not the
  aliases, are the `page_emails`: Pushover drops the mail SNS sends;
- a Postmark account with one server (https://postmarkapp.com, Basic, $15 a
  month for 10,000 mails), which every site mails through;
- the Cloudflare zone for each site's host names;
- the address or network you run `kubectl` from, as a CIDR (`admin_cidrs`).

No AWS key is ever written into this repository, a workflow or a variable
file. People use Identity Center sessions (`aws sso login`); CI uses GitHub
OIDC; pods use Pod Identity.

## 2. Bootstrap from a new account

The management account is your own AWS account (decision 16). It turns on
AWS Organizations and holds nothing but the organization; every workload is
in a member account made in step 3.

### Step 1. A temporary bootstrap user

Sign in to the management account as root, in the console:

1. IAM, Security credentials (of the root user): assign an MFA device (your
   hardware key). Delete any root access key listed there.
2. Account (top right, your name, Account), AWS Regions: **enable Europe
   (Milan) `eu-south-1`**. Milan is an opt-in region; nothing below works
   until it shows "Enabled" (a few minutes). The member accounts get it from
   step 4 (`aws_account_region` in `envs/management`).
3. IAM, Users, Create user: `trovato-bootstrap`, no console access. Attach
   the policy `AdministratorAccess` directly.
4. The user, Security credentials: assign an MFA device; create an access key
   (use case: Command Line Interface). Keep the window open.
5. Sign out of root.

On your machine, store the key in the AWS CLI's own file (never in this
repository):

```sh
aws configure --profile trovato-bootstrap
# Access key ID, secret access key from the window; region eu-south-1; output json
export AWS_PROFILE=trovato-bootstrap
aws sts get-caller-identity
```

This user is deleted in step 5. Its key is the only long lived key that
exists during the bootstrap.

### Step 2. The state bucket

```sh
cd deploy/aws/bootstrap
tofu init
tofu apply
tofu output -raw state_tfvars > ../state.tfvars
cp backend.tf.after-first-apply backend.tf
tofu init -migrate-state -var-file=../state.tfvars
# "Do you want to copy existing state to the new backend?" yes
rm -f terraform.tfstate terraform.tfstate.backup
cd ../../..
```

`deploy/aws/state.tfvars` and `deploy/aws/bootstrap/backend.tf` are ignored
by git: they name your account's bucket. Keep a copy of `state.tfvars` in
your password manager; every admin needs it.

### Step 3. The organization and its accounts

Edit `deploy/aws/envs/management/terraform.tfvars`:

- `account_emails`: one address per account. Plus addresses on one mailbox
  work (`you+trovato-log@example.com`). Leave `scratch` empty for no scratch
  account.
- `admins`: at least two people. The user name is what each signs in with.
- `billing_emails`, `page_emails` (the Pushover aliases, section 15),
  `morning_emails`.

Identity Center needs the organization before it can be turned on, so the
first apply is in two parts:

```sh
cd deploy/aws/envs/management
tofu init -var-file=../../state.tfvars
tofu apply -var-file=../../state.tfvars -target=aws_organizations_organization.this
```

### Step 4. Turn on Identity Center (console, once)

In the management account's console, in Milan (`eu-south-1`): IAM Identity
Center, Enable, "Enable with AWS Organizations". Then, under Settings,
Authentication:

- require MFA every sign-in, security keys only ("Security keys and built-in
  authenticators"); "Users can add and register their own MFA devices";
- Standard authentication: turn on **"Send email OTP for users created from
  API"**. The admins are made by tofu (the Identity Store API), and without
  this they get no invitation and have no password.

Then the rest of the management environment:

```sh
tofu apply -var-file=../../state.tfvars
tofu output -var-file=../../state.tfvars
cd ../../../..
```

Write down the outputs: `organization_id`, `management_account_id`,
`log_archive_account_id`, `prod_account_id`, `scratch_account_id`.

Each admin gets an email from Identity Center with a one-time password: sign
in, set a password, register the hardware key. If an email does not come:
Identity Center, Users, the user, Reset password, "Generate a one-time
password and share the password with the user". The AWS access portal URL is under Identity
Center, Settings ("AWS access portal URL").

Each SNS subscription (`page_emails`, `morning_emails`) sends a confirmation
email (for a page it is in the forwarding mailbox, and a notification). **Do not click its link**:
confirm it with the command in `docs/deployment/on-call.md`, "Joining", so
that nobody who sees a later mail can unsubscribe you with its link.
There are topics per account and region watched: management in
us-east-1, Milan and Frankfurt now; the log archive in us-east-1 and Frankfurt
(step 6); production in us-east-1, Milan and Frankfurt (step 7). Eight pairs,
and one more in Milan for what must be acted on by day (`day_emails`),
so with two admins, each with one address for each, expect 34
confirmations in all, 12 of them now; confirm every one, or that one stays
silent.

AWS service linked roles (`AWSServiceRoleFor*`, such as the one EKS Auto Mode
uses to keep its EventBridge rule current) do not page and send no morning
email, whatever they change, except `AWSServiceRoleForSSO`, which stays an
operator so its IAM provisioning is a morning item; the module variable `aws_service_role_patterns`
sets the list. Root use, the management account's access role,
stopping a trail and GuardDuty findings still page for everyone, service roles
included, and a person steering a service is seen under their own identity. A
change to these rules takes effect only with a `tofu apply` in each env that
uses the module (management, log-archive and each install).

#### What a root console visit sends, and what an alert looks like

Root pages on what matters, once per console visit: the sign-in (a failed one
too), then one page for each change root makes, and one for any read-only call
by root that did not come from a console session (root has no access keys, so
such a call is a stranger). A read-only call from a console session pages
nothing and sends no mail: the sign-in already announced the session, and the
trail keeps every call. (Before, every call root made was a page, and the
console's own background reads made about thirty in a minute.)

Every alert, page and morning, is plain text: one sentence first, then
labelled lines, then a link to the full event (CloudTrail event history, or
the finding in GuardDuty),
never the event's JSON. A root sign-in arrives as:

```text
Root user sign-in attempt to the Trovato console, result Success, account 953326304502.
rule: A root user sign-in attempt to the console (success or failure)
result: Success
account: 953326304502
region: us-east-1
who: arn:aws:iam::953326304502:root
event: signin.amazonaws.com ConsoleLogin
source IP: 45.141.229.84
MFA: Yes
time (UTC): 2026-12-15T14:08:01Z
event id: bbbbbbbb-0000-0000-0000-000000000002
https://us-east-1.console.aws.amazon.com/cloudtrailv2/home?region=us-east-1#/events/bbbbbbbb-0000-0000-0000-000000000002
```

A value the event does not carry leaves its line empty (`MFA: `). EventBridge
mails every such alert from SNS with the subject "AWS Notification Message";
`scripts/test-alert-patterns.sh` renders each template over sample events.

This change reaches an account only with a `tofu apply` in every env that uses
the alerts module: management first, then log-archive, then each install and
scratch (the `tofu apply` commands: management above, log-archive and the
installs in the steps below).

### Step 5. Admin sessions, the state grant, and no more bootstrap user

On each admin's machine, one profile per account (the start URL is the
access portal URL, the region `eu-south-1`):

```sh
aws configure sso --profile trovato-management   # account: management, role: TrovatoAdmin
aws configure sso --profile trovato-prod         # account: trovato-prod-eu, role: TrovatoAdmin
aws configure sso --profile trovato-scratch      # account: trovato-scratch, role: TrovatoAdmin
aws configure sso --profile trovato-audit        # account: trovato-log-archive, role: TrovatoAuditor
aws sso login --profile trovato-management
```

Let each member account's admins use their own environment's state, and
nothing else in the bucket (the ids from step 4):

```sh
export AWS_PROFILE=trovato-management
cd deploy/aws/bootstrap
tofu init -var-file=../state.tfvars
tofu apply -var-file=../state.tfvars -var organization_id=o-xxxxxxxxxx \
  -var 'member_state={"PROD_ACCOUNT_ID"="eu-south-1-prod","SCRATCH_ACCOUNT_ID"="scratch"}'
cd ../../..
```

Keep that command (in the password manager, beside `state.tfvars`): every
later apply of `bootstrap/` needs the same two values.

Then delete the bootstrap user, as the management admin (an operator's IAM
change: a morning email, no page):

```sh
aws iam list-access-keys --user-name trovato-bootstrap --query 'AccessKeyMetadata[].AccessKeyId' --output text
aws iam delete-access-key --user-name trovato-bootstrap --access-key-id AKIA...
aws iam list-mfa-devices --user-name trovato-bootstrap --query 'MFADevices[].SerialNumber' --output text
aws iam deactivate-mfa-device --user-name trovato-bootstrap --serial-number arn:aws:iam::MANAGEMENT_ACCOUNT_ID:u2f/user/trovato-bootstrap/...
aws iam detach-user-policy --user-name trovato-bootstrap --policy-arn arn:aws:iam::aws:policy/AdministratorAccess
aws iam delete-user --user-name trovato-bootstrap
aws configure --profile trovato-bootstrap set aws_access_key_id ""
aws configure --profile trovato-bootstrap set aws_secret_access_key ""
```

Member accounts have no root password and no root key: `envs/management`
turns on centralized root access before it creates them, and accounts made
after that have no root credentials at all
(https://docs.aws.amazon.com/IAM/latest/UserGuide/id_root-user.html#id_root-user-access-management).
Check once: `aws iam list-organizations-features` lists
`RootCredentialsManagement` and `RootSessions`, and IAM, Root access
management shows no root user credentials for any member account. An
account that has them (one invited in, or made by hand
before the feature): there, "Delete root user credentials". A root task in a member account
(say, deleting a bucket policy that locks everyone out) is done from the
management account: IAM, Root access management, "Take privileged action".

### Step 6. The log archive

Edit `deploy/aws/envs/log-archive/terraform.tfvars`: the three ids from
step 4, and `page_emails` and `morning_emails` as in step 4 (tofu refuses
empty lists: with none, the log archive's alerts would go to no one).
`github_enterprise` stays empty until step 10. Then:

```sh
export AWS_PROFILE=trovato-management
cd deploy/aws/envs/log-archive
tofu init -var-file=../../state.tfvars
tofu apply -var-file=../../state.tfvars
cd ../../../..
```

The trail's bucket is under Object Lock in compliance mode for 400 days: not
even root can delete an object before then. That is the point.

### Step 7. Production

Edit `deploy/aws/envs/eu-south-1-prod/terraform.tfvars`:

- `account_id`: `prod_account_id` from step 4;
- `admin_cidrs`: where you run `kubectl` from, each `/16` or narrower (a
  validation refuses anything wider);
- `sites`: as it is (trovato.rs), or see "Adding a site";
- `page_emails`, `morning_emails`, `day_emails`;
- `origin_checker_cidrs`: leave it empty until section 15;
- the Cloudflare ranges are current as of 2026-11-29 (section 8).

The first apply runs from the management session through the account's
`OrganizationAccountAccessRole`, because the admins' role in the new account
is made by step 4's assignment and EKS access is given to it by name:

```sh
export AWS_PROFILE=trovato-management
cd deploy/aws/envs/eu-south-1-prod
tofu init -var-file=../../state.tfvars
tofu apply -var-file=../../state.tfvars -var assume_role_arn=arn:aws:iam::PROD_ACCOUNT_ID:role/OrganizationAccountAccessRole
cd ../../../..
```

It takes 30 to 45 minutes (the cluster and the database are most of it).
From now on, everything in production runs as the admins' own role:

```sh
aws sso login --profile trovato-prod
export AWS_PROFILE=trovato-prod
tofu -chdir=deploy/aws/envs/eu-south-1-prod plan -var-file=../../state.tfvars
# "No changes."
```

The next prod apply after BG74 imports the two default routes (the public
and private route tables' `0.0.0.0/0`, now `aws_route` resources, so routes
AWS adds itself stay untouched). Expect "2 to import, 0 to add, 0 to change,
0 to destroy" before you type `yes`. After that apply, a plan says "No
changes." and the two `import` blocks at the end of
`envs/eu-south-1-prod/main.tf` can be deleted.

Mail goes through Postmark ([section 7](#7-mail-and-rotating-its-token) says
how it works). In the Postmark account:

1. Servers, Create Server: `trovato`, type Live. Its API Tokens tab shows the
   server token; step 9 asks for it. Do not put it in a file you keep.
2. Sender Signatures, Add Domain, for each site's `mail_domain`
   (`trovato.rs`). Its DNS Settings page then shows two records. Add both in
   Cloudflare, in that domain's zone, **DNS only**, with the host names and
   values copied from that page:

   | Record | Type | Name | Value |
   |---|---|---|---|
   | DKIM | TXT | the page's own, like `20261224101112pm._domainkey` | the page's own, starting `k=rsa;p=` |
   | Return-Path | CNAME | `pm_bounces` | `pm.mtasv.net` |

   Press Verify beside each. It can take up to 48 hours
   (https://postmarkapp.com/support/article/1046-how-do-i-verify-a-domain).
3. If the domain has no DMARC record, add one: TXT, name `_dmarc`, value
   `v=DMARC1; p=none;`.
4. A new account sends only to its own domain until Postmark approves it:
   ask for approval on the account's page (Request Approval).

### Step 8. The platform inside the cluster

```sh
deploy/aws/scripts/platform.sh
kubectl get nodepool,nodeclass
kubectl -n external-secrets get pods
```

This adds the cluster to your kubeconfig as context `trovato` (scratch's is
`trovato-scratch`), applies the node class and pool, makes the
metrics-server and EFS CSI add-ons once there is a node for them (a few
minutes), applies the load balancer class and network policy enforcement,
installs External Secrets (chart 2.15.0) with the rule that a namespace reads
secrets as its own role only, and makes the `trovato-dba` namespace for the
database step.

Every script names its context (`TROVATO_ENV` picks it), so working in
scratch never touches production whatever the current context is. The
`kubectl` commands in this file assume the current context is the one you
mean: `kubectl config use-context trovato` first.

### Step 9. Shared secrets, then the first site

```sh
deploy/aws/scripts/init-secrets.sh
```

This sets the Valkey AUTH token and asks for the Postmark server token from
step 7 (typed or pasted, not shown; `--postmark-token-file <file>` reads it
from a file instead). It writes each into Secrets Manager through a file only
you can read, and prints neither. Until it has run, Valkey takes connections
with no token (only the cluster's nodes can reach it), and `add-site.sh`
refuses to start a site. Safe to run again: it finishes a run that stopped
partway.

Then the first site, with an image already in its ECR repository (CI pushes
it, section 3: do its step 3 first, the CI push role and the repository's
branch and tag rules, then push a release):

```sh
deploy/aws/scripts/add-site.sh trovato-rs 111122223333.dkr.ecr.eu-south-1.amazonaws.com/trovato/trovato-rs@sha256:...
```

The first run stops and prints the certificate's validation records. Add
them in Cloudflare (CNAME, **DNS only**), wait a few minutes, and run it
again. At the end it prints the load balancer's name: in Cloudflare, point
each host name at it (CNAME, **proxied**), with SSL/TLS set to **Full
(strict)**. Commit `deploy/aws/sites/trovato-rs/`.

Run again later (after a stop half way, or to re-render), name the image the
site runs: once it has servers, `add-site.sh` refuses any other, which would
change the release (that is `deploy.sh`'s job, section 4).

### Step 10. GitHub (when the enterprise exists)

GitHub keeps git events (clone, fetch, push) 7 days, so they are streamed to
the log archive (decision 7). Streaming needs GitHub Enterprise Cloud.

1. Set `github_enterprise` in `deploy/aws/envs/log-archive/terraform.tfvars`
   to the enterprise's slug, and apply as in step 6.
2. `tofu -chdir=deploy/aws/envs/log-archive output -var-file=../../state.tfvars -json log_archive | jq -r '.github_audit_role_arn, .github_audit_bucket'`
3. In GitHub: the enterprise's Settings, Audit log, Log streaming, Configure
   stream, Amazon S3, OpenID Connect. Paste the role ARN and the bucket,
   region `eu-central-1`. "Check endpoint", then Save.
4. Settings, Audit log, Settings: "Enable source IP disclosure" and "Enable
   API request events".

## 3. Adding a site

Each site has its own namespace, database and roles, Redis database, host
names and certificate, bucket, image repository and secrets (decision 15).
The platform is shared.

1. Add an entry to `sites` in `deploy/aws/envs/eu-south-1-prod/terraform.tfvars`.
   The key is the site's machine name (3 to 20 of `a-z`, `0-9` and `-`,
   starting with a letter); `redis_db` must be unused by any other site (0 to
   15):

   ```hcl
   sites = {
     trovato-rs = { ... }
     blog = {
       hostnames         = ["example.org", "www.example.org"]
       mail_domain       = "example.org"
       github_repository = "jeremyandrews/trovato"
       redis_db          = 1
     }
   }
   ```

2. Apply. This makes the site's bucket and replica, secrets (empty), web
   role and Pod Identity, image repository, EFS access point, certificate
   and CI push role:

   ```sh
   export AWS_PROFILE=trovato-prod
   tofu -chdir=deploy/aws/envs/eu-south-1-prod apply -var-file=../../state.tfvars
   ```

3. Let the site's repository push its image. The role is printed by:

   ```sh
   tofu -chdir=deploy/aws/envs/eu-south-1-prod output -var-file=../../state.tfvars -json install | jq -r '.ci_push_role_arns'
   tofu -chdir=deploy/aws/envs/eu-south-1-prod output -var-file=../../state.tfvars -json install | jq -r '.sites.blog.repository_url'
   ```

   In the site's repository, the release workflow uses
   `aws-actions/configure-aws-credentials` with `role-to-assume` set to that
   role (never a key; the `production` environment, the `main` branch or a
   `v*` tag), `aws-region: eu-south-1`, and `permissions: id-token: write`;
   then logs in to ECR and pushes `linux/arm64` (the nodes are Graviton).
   Tags are immutable: push each release once, deploy it by digest.

   The role trusts a workflow run on `main`, on a `v*` tag, or in the
   `production` environment, so in the site's repository, before the first
   push:

   - Settings, Environments, `production`: Deployment branches and tags,
     "Selected branches and tags", `main` only; and require a reviewer;
   - Settings, Rules, Rulesets, New tag ruleset: target `v*`, restrict
     creation, update and deletion to the admins.

   Without them anyone who can push a branch could deploy through the
   environment, or push a `v*` tag.

4. Add the site's `mail_domain` in Postmark and its two records in the site's
   DNS (as in section 2, step 7). Until both are verified Postmark refuses the
   site's mail, which Trovato keeps and retries.

5. Make the site:

   ```sh
   deploy/aws/scripts/add-site.sh blog 111122223333.dkr.ecr.eu-south-1.amazonaws.com/trovato/blog@sha256:...
   ```

   As in step 9: the first run prints the certificate's validation records;
   add them in Cloudflare (DNS only) and run it again. It writes the
   site's secrets (database passwords, signing keys: random, never shown),
   makes its database and roles, renders `deploy/aws/sites/blog/`, applies
   it, runs the migrations, turns on mail (section 7) and starts the servers.
   Then point the host names
   at the load balancer (proxied, Full (strict)) and commit
   `deploy/aws/sites/blog/`.

6. Stripe and Cloudflare keys, if the site uses them, are written with the
   console (Secrets Manager, `trovato/blog/stripe`, "Retrieve secret value",
   Edit) as JSON, then:

   ```sh
   kubectl -n blog annotate externalsecret trovato "force-sync=$(date +%s)" --overwrite
   kubectl -n blog rollout restart deployment/trovato
   ```

After any later apply that changes what a site uses (a new certificate, a
profile switch), render again and commit:

```sh
deploy/aws/scripts/render-site.sh blog "$(kubectl -n blog get deployment trovato -o jsonpath='{.spec.template.spec.containers[0].image}')"
kubectl apply --server-side --force-conflicts -f deploy/aws/sites/blog/
```

Server side, because the Deployment has two spread rules for the same key
(zones), and a plain `kubectl apply` over a running Deployment merges the two
into one that Kubernetes refuses (`minDomains` with `ScheduleAnyway`).
`--force-conflicts` takes over the fields an earlier plain apply owned.

Removing a site is not scripted, on purpose: its data is kept by versioning,
backups and Vault Lock whatever is done. Scale it to zero
(`kubectl -n blog scale deployment/trovato --replicas=0`) and ask before
deleting anything.

### A hosted network

A site with `hosted` set is a hosted network (host based tenancy): one install
answers for the main site's host name, for every site under `base_domain`,
and for any site's own domain listed in the site's `hostnames`. Without
`hosted` nothing changes: the manifests are the same, byte for byte. With it,
`render-site.sh` adds `TENANT_RESOLUTION_METHOD=host`, `NETWORK_HOST` and
`BASE_DOMAIN` to the site's ConfigMap, makes `SITE_URL` `https://<network_host>`
and the mail's From address `network@<network_host>` (set `mail_from` on the
site to change it; how it is sent is section 7), and renders `85-cron.yaml`: a CronJob that posts to the
site's `/cron/<key>` every minute with `Host: <network_host>`, one run at a
time, with the network policies it needs. The key is the site's `CRON_KEY` in
its `app-keys` secret (`add-site.sh` adds one to a secret that lacks it).
`deploy.sh` and `rollback.sh` keep the CronJob on the servers' image. A site
without `hosted` has no cron job here, as before; `add-site.sh` removes the
CronJob and its policies when the switch is taken off a site that had them.

Every host name the network answers goes in `hostnames`: the certificate and
the ingress rules follow it. A wildcard (`*.trovato.site`) does not cover its
apex, so list both. A host name belongs to one site (tofu refuses a list that
repeats one), and a list may not be empty.

**Decide first, if the standalone `trovato-rs` site is live.** Production's
`trovato-rs` lists exactly `trovato.rs` and `www.trovato.rs`, the names the
network is to take. They cannot stay on both, and cannot be taken off it
without naming something else, so the move is a cutover of that site: give it
other names (`hostnames = ["old.trovato.rs"]`, in the same file), apply both
changes in one plan, then run `deploy/aws/scripts/add-site.sh trovato-rs <its
current image>` to re-render its ingress and certificate before the network's
names go to the load balancer in step 6. Leaving the site out of `sites`
entirely would plan to destroy it. If trovato.rs is not served from AWS yet,
the file below is all there is to do.

The production sequence for `trovato.site`, with sites at
`<site>.trovato.site` and trovato.rs as the site `trovato-rs`. Work in
`~/trovato-ops`, a checkout of this repository, with `AWS_PROFILE=trovato-prod`:

1. In `deploy/aws/envs/eu-south-1-prod/terraform.tfvars`, add `network` to
   `sites` (the `redis_db` must be unused; `github_repository` is the
   repository whose workflow pushes the image):

   ```hcl
   sites = {
     # trovato-rs = { ... } stays, with the names above decided
     network = {
       hostnames         = ["trovato.site", "*.trovato.site", "trovato.rs", "www.trovato.rs"]
       mail_domain       = "trovato.site"
       github_repository = "jeremyandrews/trovato"
       redis_db          = 1
       hosted = {
         network_host = "trovato.site"
         base_domain  = "trovato.site"
       }
     }
   }
   ```

2. Plan, read it, apply, as `trovato-prod`, from the repository root:

   ```sh
   aws sso login --profile trovato-prod
   export AWS_PROFILE=trovato-prod
   tofu -chdir=deploy/aws/envs/eu-south-1-prod plan -var-file=../../state.tfvars
   tofu -chdir=deploy/aws/envs/eu-south-1-prod apply -var-file=../../state.tfvars
   ```

   The plan for this change adds the site's resources and its CI push role. **Known
   drift:** a plain apply in production also shows 4 updates that have
   nothing to do with the network (GuardDuty routes, the `rds.force_ssl`
   apply method and the GuardDuty agent configurations). Another change owns
   them, and `main` did not have it when this was written (check `git log --
   deploy/aws/modules/database deploy/aws/modules/install` first). If the plan
   still shows them, apply only this change:

   ```sh
   tofu -chdir=deploy/aws/envs/eu-south-1-prod apply -var-file=../../state.tfvars \
     -target='module.install.module.site["network"]' \
     -target='module.install.module.github_oidc'
   ```

   and read the plan it prints before answering yes: it must show additions
   for `network`, nothing else.

3. The certificate needs its validation records. Print them:

   ```sh
   tofu -chdir=deploy/aws/envs/eu-south-1-prod output -var-file=../../state.tfvars -json install | jq -r '.sites.network.certificate_validation[] | "\(.name)  CNAME  \(.value)"'
   ```

   In Cloudflare, add each as a DNS only CNAME in the zone its name ends in:
   the `trovato.site` and `*.trovato.site` names share one record, in the
   `trovato.site` zone; the one for `trovato.rs` and the one for
   `www.trovato.rs` go in the `trovato.rs` zone. Add `trovato.site` in Postmark
   and its two records the same way (section 2, step 7).

4. Build the network's image and push it to its ECR repository, by digest.
   trovato.rs is a stock site: every plugin it runs is in the kernel image, and
   `deploy/hosted/catalogue.toml`, the list of site plugins that are not, is
   empty. `build-network-image.sh` then copies the kernel image, unchanged and
   for both architectures, to the network's repository. (With an entry in the
   catalogue it builds those plugins and layers them on the kernel image at
   `/app/plugins-extra`, on `PLUGINS_DIR`.) Give it the release's kernel image
   by digest:

   ```sh
   docker buildx imagetools inspect ghcr.io/jeremyandrews/trovato:TAG --format '{{json .Manifest.Digest}}'
   deploy/aws/scripts/build-network-image.sh network ghcr.io/jeremyandrews/trovato@sha256:...
   ```

   (`TAG` is the release to run.) It prints the image it pushed, by digest; a
   second run with the same kernel and catalogue prints the same one without
   building. Then make the site with that image:

   ```sh
   deploy/aws/scripts/add-site.sh network 111122223333.dkr.ecr.eu-south-1.amazonaws.com/trovato/network@sha256:...
   ```

   If the certificate is not issued yet it prints the records again and stops;
   run it again once they are. When it finishes it prints the load balancer's
   name. Commit `deploy/aws/sites/network/`.

5. Install the network: a new database is not installed, and until it is the
   server sends every visitor to the installer, where the first visitor would
   make the administrator. Do this before any DNS record points at the load
   balancer. The command runs in a work pod of its own, not in a server
   ([Running a command on a site](#running-a-command-on-a-site)). The password
   is typed here, not shown, and reaches the command on standard input (set
   `ADMIN`, `MAIL` and the site name):

   ```sh
   read -rs -p 'Administrator password: ' PW; echo
   printf '%s\n' "$PW" | deploy/aws/scripts/work-pod.sh network run install --admin-user ADMIN --admin-mail MAIL --admin-password-stdin --site-name 'Trovato' --site-mail MAIL
   unset PW
   ```

6. Load the network's content and trovato.rs as its first site:

   ```sh
   deploy/aws/scripts/load-network.sh network --trovato-rs ../trovato-site OWNER
   ```

   `../trovato-site` is a checkout of `jeremyandrews/trovato-site` at the
   commit `deploy/hosted/sites/trovato-rs/setup.sh` pins (`PINNED_REV`), with
   `config/` unchanged.
   `OWNER` is the site's owner: a new account of the site `trovato-rs` (not
   the network's administrator), made with no password. The script imports
   `deploy/network-site/config` and the pictures beside it, runs
   `deploy/hosted/sites/trovato-rs/setup.sh` in one work pod, which it removes
   at the end, and prints the two commands that set the owner's password (typed, not shown) and restart the servers. Run them. It
   is safe to run again: a rerun changes nothing, and a site loaded before
   trovato.rs became a stock site is brought up to date in place. What the
   hosted site still does differently from the standalone one is in
   `deploy/hosted/sites/trovato-rs/STATUS.md`: read its open rows before the
   next step.

7. In Cloudflare, point the names at the load balancer from step 4, each a
   proxied CNAME (orange cloud): `trovato.site` and `*.trovato.site` in the
   `trovato.site` zone, `trovato.rs` and `www.trovato.rs` in the `trovato.rs`
   zone. Set SSL/TLS to Full (strict) in both zones.

Check it with `curl -sI https://trovato.site/` and `curl -sI https://trovato.rs/`,
and `kubectl --context trovato -n network get cronjob trovato-cron` (a Job
a minute). Cloudflare's universal certificate covers `trovato.site` and
`*.trovato.site`, one level down, which is what the sites use.

### Running a command on a site

Every `trovato` command on a site on AWS runs in a work pod, never with
`kubectl exec` in a server. A command is a kernel of its own: in a server's
container it adds about 470 MB to the 660 MB a server holds once it has
worked for a while, and a server past its memory limit is killed. A work pod
is made from the live Deployment's own pod (the servers' image, settings,
Secret, service account, volumes and security settings, and nothing they lack),
without the probes, with memory of its own, and labelled
`app.kubernetes.io/component=work`: the Service sends it no request, and the
autoscaler, the disruption budget and the zone spread do not count it as a
server. Kubernetes ends it after four hours (`WORK_POD_SECONDS`) even if nobody
removes it.

```sh
deploy/aws/scripts/work-pod.sh SITE run ARGUMENTS   # one command; removed after, Ctrl-C too
deploy/aws/scripts/work-pod.sh SITE start           # a pod that waits; prints its exec prefix
deploy/aws/scripts/work-pod.sh SITE stop NAME       # removes it; refuses any other pod
```

`run` passes standard input to the command, shows its output and exits with
its status. A password goes on standard input, never in the arguments, which
reach the Kubernetes API as a command line: `run` refuses a password after
the user name of `user reset-password` and `--admin-password` (`generate`,
which is not run on AWS). To set a user's password:

```sh
read -rs -p 'Password: ' PW; echo
printf '%s\n' "$PW" | deploy/aws/scripts/work-pod.sh network run user reset-password NAME --site trovato-rs
unset PW
```

`start` is for a script that runs many commands or stages files: it prints
`kubectl --context trovato -n SITE exec -i pod/trovato-work-... --`, the prefix
that runs a program in the pod, and the script calls `stop` with the pod's
name when it ends, on a failure too (`load-network.sh` does this). The load
script of a site kept in another repository takes that prefix as its exec
prefix, in place of `kubectl ... exec -i deploy/trovato --`.

What a command changes reaches the servers as it does from a command in a
server's container, which is a separate process too: settings, content and
accounts through PostgreSQL, with the caches' counters in Valkey, which every
server reads four times a second; files through S3; a search rebuild as a
request in the database, which a server's cron carries out on the Pagefind
volume. A plugin enabled or disabled is loaded at the servers' next restart.
A file a command reads (`config import /tmp/x`,
`site static import SITE /tmp/x`) must be in the work pod: stage it in its
`/tmp` through `start`'s prefix (`PREFIX mkdir /tmp/x`, then
`tar -C DIR -cf - . | PREFIX tar -C /tmp/x -xf -`). A command that writes
files must be given a directory in the pod's `/tmp`, its own scratch space (the
root file system is read only, and `/shared` is the servers' Pagefind volume):
`PREFIX ./trovato config export /tmp/out`, which with no directory would
write in `/app/config` and fail. The files go with the pod: copy them out
before `stop` (`PREFIX tar -C /tmp/out -cf - . | tar -C DIR -xf -`). Two
commands have no use on AWS, in a work pod as in a server:
`plugin install` copies into the pod's own plugin directory, which no server
reads (a plugin reaches the servers in the image), and `files migrate-to-s3`
reads a local uploads directory, which a site on S3 never had.

The servers' memory: each asks for 768Mi, what a warm server holds and a
little more, with a limit of 1536Mi. A `t4g.medium` has 4 GiB; EKS keeps
255Mi plus 11Mi a pod (17 on that size) for itself and 100Mi for eviction,
which leaves about 3.3 GiB. Two servers ask for 1536Mi, and the collector
and kube-state-metrics, if both land on the same node, 240Mi more: 1776Mi,
so two servers still fit one node, with room for a work pod (512Mi) beside
them.

## 4. Deploying and rolling back

The scripts call only kubectl (decision 8). The kubeconfig `platform.sh` wrote
runs `aws eks get-token`, so with it they need a live Identity Center
session (`aws sso login --profile trovato-prod`). With your break-glass file
they need no AWS session at all (section 13).

```sh
deploy/aws/scripts/deploy.sh trovato-rs 111122223333.dkr.ecr.eu-south-1.amazonaws.com/trovato/trovato-rs@sha256:...
git add deploy/aws/sites/trovato-rs/50-deployment.yaml && git commit -m "trovato-rs: deploy ..."
```

A hosted network deploys the image `build-network-image.sh` prints for the
new kernel release (step 4 of A hosted network): the kernel image as its own
repository holds it, with the catalogue's site plugins when there are any.

**The `network` site's image also carries AgriturismoPuro** (since
2026-12-22): the plugins `agp_booking` and `agp_site` in `/app/plugins-extra`,
the theme Castagno in `/app/themes-extra`, and the site's area map and house
painting in `/app/static-extra/agp`, on `PLUGINS_DIR`, `THEMES_DIR` and
`STATIC_DIR`. Every later image of `network` must therefore start with that
repository's `deploy/hosted/aws-image.sh <base image@sha256:digest>` over the
new base. Deploy the base itself and `agriturismopuro.trovato.site` loses its pages and its
look. The repository is on the Studio only
(`/Users/jandrews/jesse-runs/local/agriturismopuro.git`); its
`docs/hosted/AWS.md` has the steps.

**It carries the travel site's plugins too** (since 2026-12-24):
`trovato_groups`, `travel_access` and `travel_audiences` in
`/app/plugins-extra`, which keep the private details of `travel.trovato.site`
private. Every later image of `network` needs both layers: AgriturismoPuro's
over the new base first, then travel's `deploy/hosted/aws-image.sh` over the
image that prints, and then the dive site's (below). That
repository is on the Studio only too
(`/Users/jandrews/jesse-runs/local/travel.git`, `docs/hosted/AWS.md`).

**And the dive site's theme** (since 2026-12-31): `darkwater`, in
`/app/themes-extra`, without which `alaskadeepadventures.trovato.site` falls back
to a stock look. Its `deploy/hosted/aws-image.sh` goes over the image travel's
prints, and the digest it prints is then the one to give `deploy.sh`
(`/Users/jandrews/jesse-runs/local/alaskadeepadventures.git`, `docs/AWS.md`).

`trovato_groups` is a name the kernel keeps for itself, so it loads from
`/app/plugins-extra` only because `PLUGIN_OVERRIDES` names it: the entry of
`network` in `deploy/aws/plugin-overrides.json`, which `render-site.sh` reads.
A site with no entry there has no `PLUGIN_OVERRIDES`. Add a site's entry there,
never in its rendered `30-config.yaml`, or the next render drops it.

`deploy.sh` first asks the new image whether it may migrate the site's schema
(`trovato migrate --check`), and stops, with nothing changed, when it would skip a
release, also one that running servers are behind, after a rollback or in a
rollout that has not finished. Deploy the releases it names in order, or take them
in one step with the site down:

```sh
site=trovato-rs image=...@sha256:...      # the newest release
kubectl -n $site scale deployment/trovato --replicas=0
kubectl -n $site wait --for=delete pod -l app.kubernetes.io/component=server --timeout=5m
# Nothing writes now: take a snapshot of the database.
kubectl -n $site delete job migrate-skip --ignore-not-found
IMAGE=$image RELEASE=skip bash -c 'source deploy/aws/scripts/lib.sh; render "$0"' \
  deploy/aws/sites/$site/migrate-job.yaml.template |
  sed 's/"migrate"]/"migrate", "--servers-stopped"]/' | kubectl apply -f -
kubectl -n $site wait --for=condition=complete --timeout=15m job/migrate-skip
deploy/aws/scripts/deploy.sh $site $image
kubectl -n $site scale deployment/trovato --replicas=1   # the autoscaler does the rest
```

After that the way back is the snapshot: `rollback.sh` refuses an image older
than the release before the newest one deployed.

`deploy.sh` then runs the release's migrations as a Job; if they fail, the
running release is untouched. Then it replaces the servers one at a time, so
one zone at a time: a new server must pass its readiness check, and the load
balancer's, before an old one is drained. That is the same path a zone uses
when it is emptied (section 14), so every deploy practises it. It also moves
the restore drill to the new image.

```sh
deploy/aws/scripts/rollback.sh trovato-rs                       # the release before this one
deploy/aws/scripts/rollback.sh trovato-rs 1111...@sha256:...    # a named release
```

`deploy.sh` records the image it replaces on the Deployment
(`trovato.io/previous-image`), and `rollback.sh` with no image goes back to
it: not `kubectl rollout undo`, because a restart (a changed secret) makes a
revision with the same image. A rollback records the image it
left, so running it twice goes forward again. A rollback that stopped (its
rollout timed out, or the run was cut off) is finished by running the same
command again: it waits for the rollout, then records the way back and
updates the manifest.

A release that fixes a security hole is a rollback floor (`UPGRADING.md`):
`deploy.sh` records it on the Deployment (`trovato.io/rollback-floor`), and
`rollback.sh` refuses an image older than it. Deploy a fixed release instead.

The schema is never rolled back: every migration keeps the previous release
working (expand, then contract; `docs/deployment/upgrades.md`).

## 5. Sleeping and waking the platform

The platform has two sizes (decision 14). `launch` is full size; `sleep`
costs about half (about $305 a month against $545) for a time when the
sites are quiet. The switch keeps all data and rebuilds nothing.

| | launch | sleep |
|---|---|---|
| Database | `db.t4g.medium`, Multi-AZ | `db.t4g.small`, single-AZ |
| Valkey | two `cache.t4g.small`, automatic failover | one `cache.t4g.micro` |
| Servers per site | 3 to 4 | 1 to 2 |
| GuardDuty | detector and every protection | detector only |
| GitHub audit streaming | on | paused by hand (To sleep, below) |
| The monthly restore drill | on | on |
| The monthly failover drills | on | they run and change nothing |
| Backups, audit trail, TLS, alerts | on | on |

The only pages today are the security alerts. The status page and the
availability pages (database down, writes failing) are not built yet, so an
outage at night pages no one, asleep or awake.

### To sleep

In daytime, with someone watching. Each apply prints its plan and asks
`yes`: read it, because it also carries any other change waiting in the
code (expect the database, Valkey and GuardDuty, nothing else).

```sh
aws sso login --profile trovato-prod
export AWS_PROFILE=trovato-prod
deploy/aws/scripts/set-profile.sh sleep
git add deploy/aws/envs/eu-south-1-prod/profile.auto.tfvars deploy/aws/sites
git commit -m "Platform asleep"
git push
```

Then, if no git event streaming is wanted while asleep: in GitHub, the
enterprise's Settings, Audit log, Log streaming, pause the stream; and in
Billing, move the enterprise off Enterprise Cloud. (Git events are then kept
7 days at GitHub only.)

### To wake

```sh
aws sso login --profile trovato-prod
export AWS_PROFILE=trovato-prod
deploy/aws/scripts/set-profile.sh launch
git add deploy/aws/envs/eu-south-1-prod/profile.auto.tfvars deploy/aws/sites
git commit -m "Platform awake"
git push
```

Then restore Enterprise Cloud and resume the stream, if they were stopped.

### What happens, and the downtime

Each switch is two applies, so the database fails over once and is never
rebooted as a single instance:

| Step | To sleep | To wake |
|---|---|---|
| 1 | Database to `db.t4g.small`, still Multi-AZ: the standby is changed, then a **failover, 60 to 120 s** of failed writes. Valkey to one `cache.t4g.micro`, online. | Database gains a standby, still `db.t4g.small`: **no downtime**, but writes may be slower until the standby's disk is filled in the background (at 50 GB, minutes). Valkey to two `cache.t4g.small`, online. |
| 2 | The standby is removed: **no downtime**. | Database to `db.t4g.medium`: the standby is changed, then a **failover, 60 to 120 s** of failed writes. |
| then | Each site's servers: 1 to 2 | Each site's servers: 3 to 4 |

So each switch costs one window of 60 to 120 seconds in which writes and the
admin fail and pages not in Cloudflare's cache are slow or fail. Readers
served from Cloudflare's cache see nothing. Trovato itself is back within a
second of the database (measured locally: readiness returned 0.27 s after
Postgres accepted connections again). The whole switch takes longer than
the window, typically tens of minutes for each database step. The script
prints the time of each step. If it stops, run it again: it looks at the
database and skips step 1 when it is done, so a rerun never costs a second
failover.

Not yet proved against AWS, so switch scratch both ways before production's
first switch and time it:

- whether ElastiCache takes the node type change and the failover change in
  one call (the provider sends them together);
- that a class change on a Multi-AZ instance changes the standby first and
  costs one failover. AWS lists "an RDS DB instance modification" among the
  causes of a failover and gives 60 to 120 seconds for one, but no page
  states the order.

`aws rds wait db-instance-available` gives up after 30 minutes; a slow
step then ends the script with an error. Run it again: it waits for the
database first and skips what is done.

Sources:

- a modification can cause a failover, typically 60 to 120 seconds:
  https://docs.aws.amazon.com/AmazonRDS/latest/UserGuide/Concepts.MultiAZ.Failover.html
- adding a standby has no downtime, may slow writes while its volume
  initializes in the background, and AWS advises against it for a busy
  production instance (here it runs on the small class, in daytime, watched):
  https://docs.aws.amazon.com/AmazonRDS/latest/UserGuide/Concepts.MultiAZ.Migrating.html
- removing it does not touch the primary:
  https://repost.aws/knowledge-center/rds-convert-single-az-multi-az
- Valkey changes size online:
  https://docs.aws.amazon.com/AmazonElastiCache/latest/dg/redis-cluster-vertical-scaling.html
- and adds or removes the replica with no downtime:
  https://docs.aws.amazon.com/AmazonElastiCache/latest/APIReference/API_DecreaseReplicaCount.html

No alert fires for the switch itself: it changes no IAM, key, trail or
bucket policy.

### What is lost while asleep

- **Automatic database failover.** Asleep there is one database and no
  standby. If the machine under it fails, RDS replaces it by itself: expect
  minutes to tens of minutes without writes. If its zone or its disk is lost,
  nothing heals it: someone restores it to another zone by hand
  ([restore runbook](../../docs/deployment/restore-runbook.md)), the last 5
  minutes of writes are gone, and AWS says to expect this to take several
  hours for a single zone database
  (https://aws.amazon.com/rds/features/multi-az/). Either pages after ten
  minutes without writes, once section 15 is set up. Point in time recovery and the daily backups are unchanged.
- **The failover drills.** There is nothing to fail over to, so the monthly
  job says so and does nothing. The restore drill still runs.
- **The Valkey replica.** If the one node fails, Redis comes back empty:
  everyone signed in is signed out, caches are cold, rate limits reset. Nothing
  else is lost (decision 4).
- **Spare servers.** With one server per site, a node replacement moves the
  only pod: seconds to a minute without writes. A deploy does not (the new
  pod starts before the old one stops).
- **GuardDuty's S3, EKS, RDS login and runtime protections.** The detector
  still reads CloudTrail, VPC flow logs and DNS.
- **GitHub git event streaming**, if the enterprise plan was stopped.
- **Headroom.** `db.t4g.small` has 2 GiB of memory and about 200
  connections: enough for a few quiet sites.

## 6. Moving billing to a company

Nothing is rebuilt (decision 16).

**Usually, just change who pays.** In the management account's console:

1. Account (top right, your name, Account): the company's legal name,
   address and contact.
2. Billing and Cost Management, Payment preferences: add the company's card
   or invoice payment, make it the default, remove yours.
3. Billing and Cost Management, Tax settings: the company's VAT number
   (Italian `IT...`); "Use these settings for all member accounts".
4. If the company buys through an AWS reseller or a Partner, they move the
   management account onto their billing; ask them, it is also a billing
   change only.

The account, the organization, every member account and every resource stay
as they are, and nothing in this directory changes. Update `billing_emails`
in `deploy/aws/envs/management/terraform.tfvars` and apply.

**Only if the company must own the organization itself** (an organization it
already has): move the member accounts into it, one at a time. This is a move,
not a rebuild. Production keeps running throughout.

1. In the company's organization: run `envs/management` there (its own
   copy, with its own state bucket from `bootstrap/`), so that its guardrail
   policy, Identity Center users and organization trail exist first.
2. Before the move, in each account to move: copy its state out of our
   state bucket (`aws s3 cp --recursive s3://trovato-tofu-state-MGMT_ID/eu-south-1-prod/ ./state-backup/`,
   while you can still read it): our state key admits only sessions from
   our organization (`aws:PrincipalOrgID`), so after the move the account
   cannot read its state there.
3. The account needs a root user of its own to stand alone, and centralized
   root access removed it. In ours, as the management admin: IAM, Root
   access management, the account, "Take privileged action", "Allow
   password recovery"; then set the root password through "Forgot
   password" on the account's email, with a hardware key, and give the
   account a payment method (Billing, Payment preferences, signed in as
   that root).
4. Remove it: `aws organizations remove-account-from-organization --account-id PROD_ACCOUNT_ID`.
   No policy needs detaching first: the guardrails bind the member
   accounts, not the management account that removes them. From this moment
   our Identity Center no longer reaches the account; until the company's
   does, the way in is that root user. Production keeps running: nothing in
   the account changes.
5. From the company's organization, invite it
   (`aws organizations invite-account-to-organization --target Id=PROD_ACCOUNT_ID,Type=ACCOUNT`),
   accept the invitation as the account's root, then assign the company's
   Identity Center users to it and delete the root password again
   (centralized root access, in the company's organization).
6. Do the same for the log archive. Its Object Locked logs stay in it and
   move with it.
7. Change `account_id`s and the state bucket in `state.tfvars` to the new
   ones, put the copied state into the company's bucket, `tofu init
   -migrate-state` in each environment, and apply.

https://docs.aws.amazon.com/organizations/latest/userguide/orgs_manage_accounts_remove.html

## 7. Mail, and rotating its token

### Mail

Every site mails through Postmark, with the plugin `trovato_mail_postmark`
that ships in the kernel image (decision 6; [Mail through a
plugin](../../docs/deployment/mail-slot.md)). One server token serves the
whole install: it is in `trovato/shared/mail`, External Secrets passes it to
each site, and a Job (`mail-setup.sh`, which `deploy.sh` runs before a new
site's first server) enables the plugin and stores the token in the site. The
order matters: a server refuses to start on a mail plugin that is not enabled.
On a hosted network this covers every site: the mail worker sends for all of
them.

`deploy/aws/mail-transport.json` names another route for a site that wants
one. A site it does not name gets Postmark.

**Moving a site that is already running** (its manifests were rendered before
this, as `network`'s were: it has the token in its own `app-keys` secret).
Store the shared token first, or the next render asks External Secrets for a
key that is not there:

```sh
aws sso login --profile trovato-prod
export AWS_PROFILE=trovato-prod
deploy/aws/scripts/init-secrets.sh          # asks for the Postmark token; Valkey "already requires" its own: fine
site=network
image="$(kubectl --context trovato -n $site get deployment trovato -o jsonpath='{.spec.template.spec.containers[0].image}')"
deploy/aws/scripts/render-site.sh $site "$image"
git diff deploy/aws/sites/$site             # read it
kubectl --context trovato apply -f deploy/aws/sites/$site/20-secrets.yaml
kubectl --context trovato -n $site wait --for=condition=Ready externalsecret/trovato --timeout=5m
deploy/aws/scripts/mail-setup.sh $site
kubectl --context trovato apply --server-side --force-conflicts -f deploy/aws/sites/$site/
```

`mail-setup.sh` says "Imported 0 config entities" when the site already holds
this token: that is not a failure. The apply is server side for the reason in
section 3. If the rendered manifests changed the Deployment, its servers are
replaced one at a time.

Then send a test mail: an admin's password reset is enough. Its delivery
shows on the server's Activity page in Postmark. Last, take the old copy of
the token out of the site's `app-keys` secret.

### Rotating the Postmark token

Once a year, and at once if it may have leaked. A Postmark server takes up to
three tokens at a time, so mail never stops:

1. In Postmark: the server, API Tokens, generate another token.
2. Give it to the sites. It is asked for, not shown, and never an argument:

   ```sh
   aws sso login --profile trovato-prod
   export AWS_PROFILE=trovato-prod
   deploy/aws/scripts/rotate-postmark-token.sh
   ```

   It writes the token to `trovato/shared/mail`, waits until each site's
   Secret holds it, and has each site store it. No server restarts. If it
   stops partway, run it again with the same token: the old one still works.
3. Send a test mail, then delete the old token in Postmark.

### Mail over SES

Off by default, and not needed for anything above. It exists for bulk mail
later, and only for a region whose SES has an SMTP endpoint: `eu-south-1` has
none (`email-smtp.eu-south-1.amazonaws.com` does not resolve). To turn it on,
set `ses_enabled = true` in the environment's `terraform.tfvars` and apply,
which makes each `mail_domain`'s SES identity and the SMTP user
`trovato-ses-smtp`; then put the DKIM records in Cloudflare (DNS only) and ask
for production access (SES starts in a sandbox that sends only to verified
addresses):

```sh
tofu -chdir=deploy/aws/envs/eu-south-1-prod output -var-file=../../state.tfvars -json install | jq -r '.dkim_records[] | "\(.name)  CNAME  \(.value)"'
aws sesv2 put-account-details --production-access-enabled --mail-type TRANSACTIONAL \
  --website-url https://trovato.rs --contact-language EN \
  --use-case-description "Account and password mail for the Trovato sites' own users; no lists, no marketing."
deploy/aws/scripts/init-secrets.sh          # makes the SMTP key
```

and give the site the route `builtin` in `deploy/aws/mail-transport.json`
before rendering it. `render-site.sh` refuses that route while SES is off.

**The first apply after this change, in an install that had SES on**, plans to
destroy the SES identities and the user `trovato-ses-smtp`. No site in Milan
can be using them. To keep them, set `ses_enabled = true` first. To let them
go, delete the user's keys before that apply: `init-secrets.sh` made them, tofu
does not know them, and AWS refuses to delete a user that has one. Expect a
morning email for each. The same plan destroys SES's configuration set and the
`smtp-key-used-on-an-api` alert in three regions, which watched that user:

```sh
aws sso login --profile trovato-prod
export AWS_PROFILE=trovato-prod
for key in $(aws iam list-access-keys --user-name trovato-ses-smtp --query 'AccessKeyMetadata[].AccessKeyId' --output text); do
  aws iam delete-access-key --user-name trovato-ses-smtp --access-key-id "$key"
done
```

### Rotating the SMTP key

Only with `ses_enabled`. The SMTP password is derived from the IAM user
`trovato-ses-smtp`'s access key, a long lived key (decision 6). It may send mail
only from the NAT gateway's address. Any use of it against an AWS API pages.
Rotate it every 90 days, and at once after such a page:

```sh
aws sso login --profile trovato-prod
export AWS_PROFILE=trovato-prod
aws iam list-access-keys --user-name trovato-ses-smtp --query 'AccessKeyMetadata[].[AccessKeyId,CreateDate]' --output text
```

Normally one key is listed. Two means a rotation stopped partway, and the
script tells the two cases apart by creation date. If `trovato/shared/mail`
holds the newer key, it finishes the rotation (sync, restart, delete the
older). If it holds the older, the newer was made by a run that stopped
before storing it: its secret is lost and nothing uses it, so the script
deletes it and rotates again. If the secret holds neither, the script stops
and says so. It never deletes the key the secret holds
(`scripts/ci-scripts-test.sh` runs each case against stand-ins). Then:

```sh
deploy/aws/scripts/rotate-smtp-key.sh
```

This does the following, in order:

1. It creates the second key and writes its derived password to
   `trovato/shared/mail`. Neither the key nor the password is printed.
2. It makes External Secrets sync each site that mails over SES at once, and
   waits until the site's Secret holds the new key. A site on Postmark is left
   alone.
3. It restarts that site's servers one at a time.
4. It deletes the old key.

The old key works until step 4, so mail never stops. If a site's Secret does
not change within 5 minutes, the script stops and keeps the old key; run it
again once the cause is fixed, and it carries on from where it stopped.

Afterwards, check that mail still goes out: an admin's password reset is
enough. Expect a morning email for the `CreateAccessKey` and
`DeleteAccessKey`.

### Changing a protected key

The logs key, the backup vaults' keys and the file replicas' key are tagged
`TrovatoProtected`. The guardrail policy (`envs/management`) refuses to
delete, disable, re-tag or re-policy them from inside a member account, so
a breach of production cannot make the logs or the backup copies
unreadable. To change one on purpose, apply from the management account
through the member's `OrganizationAccountAccessRole`, as the first apply
did:

```sh
export AWS_PROFILE=trovato-management
tofu -chdir=deploy/aws/envs/eu-south-1-prod apply -var-file=../../state.tfvars -var assume_role_arn=arn:aws:iam::PROD_ACCOUNT_ID:role/OrganizationAccountAccessRole
```

## 8. Updating Cloudflare's ranges

The load balancer takes HTTPS from Cloudflare's addresses only (and the
external checker's). When Cloudflare publishes new ranges
(https://www.cloudflare.com/ips/):

```sh
curl -fsS https://www.cloudflare.com/ips-v4
curl -fsS https://www.cloudflare.com/ips-v6
```

Put them in `cloudflare_ipv4` and `cloudflare_ipv6` in
`deploy/aws/envs/eu-south-1-prod/terraform.tfvars` (and scratch's), update the
date in the comment, apply, render each site again (they hold
`TRUSTED_PROXIES`) and commit:

```sh
tofu -chdir=deploy/aws/envs/eu-south-1-prod apply -var-file=../../state.tfvars
for site in $(tofu -chdir=deploy/aws/envs/eu-south-1-prod output -var-file=../../state.tfvars -json install | jq -r '.sites | keys[]'); do
  deploy/aws/scripts/render-site.sh "$site" "$(kubectl --context trovato -n "$site" get deployment trovato -o jsonpath='{.spec.template.spec.containers[0].image}')"
  kubectl --context trovato apply -f "deploy/aws/sites/$site/30-config.yaml"
  kubectl --context trovato -n "$site" rollout restart deployment/trovato
done
```

## 9. Building when an upstream is down

The Dockerfile's base images are pinned by digest. If Docker Hub is down,
build from the account's ECR pull-through cache of ECR Public, which serves
the same images at the same digests:

```sh
aws ecr get-login-password --region eu-south-1 | docker login --username AWS --password-stdin PROD_ACCOUNT_ID.dkr.ecr.eu-south-1.amazonaws.com
docker buildx build --platform linux/arm64 \
  --build-arg BASE_REGISTRY=PROD_ACCOUNT_ID.dkr.ecr.eu-south-1.amazonaws.com/ecr-public/docker/library \
  -t PROD_ACCOUNT_ID.dkr.ecr.eu-south-1.amazonaws.com/trovato/trovato-rs:fix-$(date +%Y%m%d%H%M) --push .
```

Without the cache, `--build-arg BASE_REGISTRY=public.ecr.aws/docker/library`
reaches ECR Public directly.

If crates.io or GitHub is down, build from a builder image instead: it has the
toolchain and every crate `Cargo.lock` names, and is in the account's own
registry once section 17 is set up. It is found by the lock file, so the fix
must not change `Cargo.lock`:

```sh
registry=PROD_ACCOUNT_ID.dkr.ecr.eu-south-1.amazonaws.com/trovato
docker buildx build --platform linux/arm64 \
  --build-context chef=docker-image://$registry/builder:$(shasum -a 256 Cargo.lock | cut -c1-16) \
  --build-arg BASE_REGISTRY=PROD_ACCOUNT_ID.dkr.ecr.eu-south-1.amazonaws.com/ecr-public/docker/library \
  -t $registry/trovato-rs:fix-$(date +%Y%m%d%H%M) --push .
```

## 10. Upgrading Kubernetes

About three times a year, in daytime, one minor version at a time, scratch
first. Before: read the version's EKS release notes and check
`kubectl get --raw /metrics | grep apiserver_requested_deprecated_apis` is empty.

```sh
# kubernetes_version = "1.36" in envs/scratch/terraform.tfvars
export AWS_PROFILE=trovato-scratch
tofu -chdir=deploy/aws/envs/scratch apply -var-file=../../state.tfvars
kubectl --context trovato-scratch get nodes   # Auto Mode replaces every node
```

EKS does not upgrade add-ons with the cluster. Move the two that `platform.sh`
made to the default version for the new release:

```sh
for addon in metrics-server aws-efs-csi-driver; do
  v="$(aws eks describe-addon-versions --addon-name "$addon" --kubernetes-version 1.36 --query 'addons[0].addonVersions[?compatibilities[?defaultVersion]].addonVersion | [0]' --output text)"
  aws eks update-addon --cluster-name trovato-scratch --addon-name "$addon" --addon-version "$v"
  aws eks wait addon-active --cluster-name trovato-scratch --addon-name "$addon"
done
```

Then the same for `envs/eu-south-1-prod` (with `--cluster-name trovato`
and `AWS_PROFILE=trovato-prod`). The control plane upgrade takes about 15
minutes with no downtime; Auto Mode then replaces the nodes, one at a time,
within the PodDisruptionBudget.

## 11. Making the API private

The cluster's API is reachable from the internet, but only from
`admin_cidrs`, and every request needs an identity (the one accepted
critical finding, decision 13). To make it private: in
`deploy/aws/modules/eks/main.tf` set `endpoint_public_access = false` and
remove the `#trivy:ignore:AVD-AWS-0040` line and its comment, then apply.
From then on `kubectl`, `deploy.sh` and `rollback.sh` work only from inside
the VPC (a VPN or an SSM session to an instance in it, neither built here),
including in an emergency.

## 12. The scratch environment

A copy of production in the `trovato-scratch` account: deletion protection
off, no Vault Lock, buckets and repositories deleted with
their contents on destroy, and its own `Sandbox` OU, where the guardrails
that would refuse the destroy (GuardDuty, protected keys) do not apply. Use it for the first apply, for upgrades and for anything risky.

```sh
# account_id = scratch_account_id in envs/scratch/terraform.tfvars
export AWS_PROFILE=trovato-management
tofu -chdir=deploy/aws/envs/scratch init -var-file=../../state.tfvars
tofu -chdir=deploy/aws/envs/scratch apply -var-file=../../state.tfvars -var assume_role_arn=arn:aws:iam::SCRATCH_ACCOUNT_ID:role/OrganizationAccountAccessRole
aws sso login --profile trovato-scratch
export AWS_PROFILE=trovato-scratch TROVATO_ENV=scratch
deploy/aws/scripts/platform.sh
deploy/aws/scripts/init-secrets.sh
deploy/aws/scripts/add-site.sh scratch 111122223333.dkr.ecr.eu-south-1.amazonaws.com/trovato-scratch/scratch@sha256:...
```

The image must be in scratch's own repository (its URL is in
`tofu -chdir=deploy/aws/envs/scratch output -var-file=../../state.tfvars -json install`):
set up scratch's CI push role as in section 3, step 3, with scratch's
outputs, and push a release to it.

What scratch proves before production first relies on it: the site's pods
start and read their secrets and files (every Pod Identity role requires the
cluster's ARN in the session tag `eks-cluster-arn`; a pod refused its role
here means that condition is wrong, so take it out of
`modules/eks/main.tf` and record it), and the sleep and wake switches
(section 5).

It starts at the sleep profile (`envs/scratch/profile.auto.tfvars`), about
$285 a month while it exists. Destroy it when done. If it was woken, put it
to sleep first: at launch GuardDuty Runtime Monitoring adds a VPC endpoint
of its own that tofu does not know and that would hold the VPC; turning it
off removes it and its security group (tagged `GuardDutyManaged=true`,
https://docs.aws.amazon.com/guardduty/latest/ug/runtime-monitoring-agent-resource-clean-up.html;
the `aws ec2 describe-vpc-endpoints` line below must print nothing). Then delete the site's namespace, which takes its Ingress (and so
the load balancer Kubernetes made, which tofu does not know either), its
pods and its volume claim, and then everything else:

```sh
export AWS_PROFILE=trovato-scratch TROVATO_ENV=scratch
deploy/aws/scripts/set-profile.sh sleep    # only if it was woken
aws ec2 describe-vpc-endpoints --filters Name=tag:GuardDutyManaged,Values=true --query 'VpcEndpoints[].VpcEndpointId' --output text
kubectl --context trovato-scratch delete namespace scratch --wait
tofu -chdir=deploy/aws/envs/scratch destroy -var-file=../../state.tfvars
```

`deploy/aws/sites/scratch/` is not committed (`.gitignore`).

## 13. Break glass

If the normal way in does not work:

| What failed | Way in |
|---|---|
| Your Identity Center session (lost key) | Your break-glass file, for a deploy or a rollback; the second admin for the rest |
| Identity Center, STS or the console, and a site is down | Your break-glass file |
| Identity Center itself, for anything else | The management account's root (password and hardware key in the password manager), then IAM, Root access management, "Take privileged action" on the member account |
| A bucket policy locks everyone out | As above: a root session in the member account, for that one task ("Unlock an S3 bucket policy", https://docs.aws.amazon.com/IAM/latest/UserGuide/id_root-user-privileged-task.html) |
| A KMS key policy no longer names the account | A root session cannot change a key policy; only AWS Support can restore access (https://docs.aws.amazon.com/kms/latest/developerguide/key-policy-default.html). Every key policy here keeps the account statement; the guardrails keep the protected ones from being re-policied at all |
| AWS's control plane in the region | Nothing to do but wait; Cloudflare keeps serving readers. Note it on the status page. |

Every root sign-in pages both admins, which is expected here: say so in the
page's thread.

### Your break-glass file

A kubeconfig whose token Kubernetes checks itself: it needs no AWS session, no
AWS command and no Identity Center. It works from the admins' networks
(`admin_cidrs`) and can deploy, roll back and read logs in the sites'
namespaces, nothing else. Each admin makes their own, every month, once the
drills are set up (section 14; their image deletes old tokens):

```sh
aws sso login --profile trovato-prod
export AWS_PROFILE=trovato-prod
deploy/aws/scripts/break-glass.sh jeremy "$HOME/break-glass"
```

Put the file's content in your password manager and delete the file. The token
stops working after 30 days, and at once when you make the next. Whoever has
it can run any image as the site, so treat it like the site's own secrets.
Lost it: run the command again, which ends the old one.

Using it, from any laptop with `kubectl`, `jq` and this repository:

```sh
export KUBECONFIG="$HOME/break-glass"     # its content, saved from the password manager, mode 600
deploy/aws/scripts/rollback.sh trovato-rs
deploy/aws/scripts/deploy.sh trovato-rs PROD_ACCOUNT_ID.dkr.ecr.eu-south-1.amazonaws.com/trovato/trovato-rs@sha256:...
rm "$HOME/break-glass"; unset KUBECONFIG
```

After adding a site, make a new file: the old one knows only the sites that
existed. Try it every quarter on scratch, with `TROVATO_ENV=scratch`.

## 14. The drills

Two jobs run every month in the cluster, in the namespace `trovato-drill`,
both at 10:00 in Italy:

| Drill | When | What it does |
|---|---|---|
| Restore | first Wednesday | Restores the database and the files into a throwaway copy, starts the site on it, checks it, measures the time (target: an hour) and deletes it. The site itself is not touched |
| Failover | first Thursday | Breaks six parts of the running platform, one after another, under load, and checks that each heals by itself within its budget |

A failed drill sends one email to `morning_emails`. It never pages. A drill
that never starts (its image does not pull, a secret is missing) is a morning
item too, a few days later (`JobNotRunning`, section 15). The budgets, and why each is what
it is, are in the design's decision 20.

### Setting them up, once

After an apply that has the drills (the plan adds `module.drills`), and once
the site runs. If that apply stops because the account already has the role
`AWSServiceRoleForFIS`, import it and apply again:
`tofu -chdir=deploy/aws/envs/eu-south-1-prod import -var-file=../../state.tfvars module.install.module.drills.aws_iam_service_linked_role.fis arn:aws:iam::PROD_ACCOUNT_ID:role/aws-service-role/fis.amazonaws.com/AWSServiceRoleForFIS`.

1. Bring the site's manifests up to date, if they were rendered before the
   drills existed (`setup-drills.sh` refuses the site otherwise: the old ones
   keep a lost zone's servers waiting for the zone). For `network` do this with
   the mail move in section 7, which renders and applies all of them:

   ```sh
   deploy/aws/scripts/render-site.sh network "$(kubectl --context trovato -n network get deployment trovato -o jsonpath='{.spec.template.spec.containers[0].image}')"
   git diff deploy/aws/sites/network          # read it
   kubectl --context trovato apply --server-side --force-conflicts -f deploy/aws/sites/network/
   ```

2. Make the load's token: sign in to the site as an administrator, open your
   account page, API tokens, and create one named `drills` with the scope
   **full** and an expiry of a year. Copy it.
3. Put the drills on the cluster, for one site:

   ```sh
   aws sso login --profile trovato-prod
   export AWS_PROFILE=trovato-prod
   deploy/aws/scripts/setup-drills.sh network
   ```

   It asks for the token (not shown; `--load-token-file <file>` reads a file),
   stores it in Secrets Manager, builds and pushes the drills' image and
   applies the two CronJobs. Run it again after a change to a drill, and with
   `--load-token-file` once a year when the token runs out: an expired one
   fails every drill with "not run: ... requests failed before anything was
   broken".
4. Try each once, in daytime, before the first month's run:

   ```sh
   deploy/aws/scripts/run-drill.sh restore
   deploy/aws/scripts/run-drill.sh pod
   ```

### Running one now

The failover drills cause the outage they measure, so run them in daytime
with someone watching. Each command follows the drill and exits as it does.

```sh
deploy/aws/scripts/run-drill.sh restore          # about an hour
deploy/aws/scripts/run-drill.sh database         # RDS fails over to its standby
deploy/aws/scripts/run-drill.sh cache            # Valkey fails over to its replica
deploy/aws/scripts/run-drill.sh zone-planned     # one zone is emptied: nothing may fail
deploy/aws/scripts/run-drill.sh zone-unplanned   # one zone loses its network for 6 minutes
deploy/aws/scripts/run-drill.sh pod              # a server is killed
deploy/aws/scripts/run-drill.sh node             # a node goes, with the servers on it
deploy/aws/scripts/run-drill.sh all              # the six above, one after another
```

To see every call that changes something, and every AWS call, without making
any: `deploy/aws/scripts/failover-drill.sh all --dry-run`.

To stop a drill, delete its Job (`kubectl --context trovato -n trovato-drill
get jobs`, then `delete job/<name>`): it undoes what it did first. If even that
fails, the zonal shift ends by itself within the hour, the network cut
after 6 minutes, and a cordoned node is freed with `kubectl uncordon <node>`.

The results so far, one line a drill:

```sh
kubectl --context trovato -n trovato-drill get configmap failover-drill-results -o json | jq -r '.data // {} | to_entries[] | "\(.key)  \(.value)"'
```

### When a failover drill fails

First check that the site serves: `curl -sI https://<host>/health/ready`. Then
read the job's log (the message names it). Its line for the drill says which
kind of request failed and for how long:

- "not run: the site was not whole": fix that first (`kubectl -n <site> get
  pods -o wide`). Nothing was broken by the drill.
- "not run: the site did not reach its most servers": both zone drills first
  run as many servers as the site may have. Look for a server left pending.
- "a server is left pending": two zones do not hold the load. Look at what
  else the nodes carry (`kubectl describe nodes`) before raising any size.
- Over the budget: run that one drill again on another day. Twice in a row is
  a real regression; compare with the earlier results above.

A failed restore drill: [the restore
runbook](../../docs/deployment/restore-runbook.md#when-the-drill-fails).

## 15. Alerts

What reaches you, and what to do about each: `docs/deployment/on-call.md`.
A **page** rings through quiet hours until you acknowledge it, and comes only
for an outage that has lasted ten minutes, a database disk that is full, or
someone breaking in. The rest is an email.

Three things send them:

| From | What it sees | Where it is |
|---|---|---|
| Grafana Cloud, outside AWS | The sites from two cities, and the servers' own numbers | `observability/` |
| CloudWatch and EventBridge | The database, its backups, Valkey, the file copies | `modules/observability` |
| EventBridge, from the audit trail | Security | `modules/alerts` |

### Setting them up, once

1. **Pushover** (https://pushover.net, $4.99 once per person and kind of
   phone; an account and licence you already have will do). Each admin: install the app, sign in, and let it override the
   phone's silent mode for high priority messages. The user key is on the page
   you see after signing in. One of you makes an application there named
   `trovato`; its page shows the API token. On that same first page, under
   "Your E-Mail Aliases", each admin makes two: one with **emergency**
   priority, for pages, and one with normal priority, for the daytime alerts.

   **Do not give AWS the aliases themselves.** Pushover's mail gateway
   silently drops what SNS sends to an alias, the confirmation included. Make
   an address of your own for each at a mail provider, with a rule there that
   forwards what arrives to the matching alias. The page address goes in
   `page_emails` in all three environments, the other in `day_emails` in
   production's (empty: the daytime alerts go to `morning_emails`). Send each
   address a mail from another account first: the phone must ring.

   Put them in the `terraform.tfvars`, apply each environment, and confirm the
   subscriptions as `docs/deployment/on-call.md`, "Joining", says; the mail to
   confirm is in your mailbox too.
2. **Grafana Cloud** (https://grafana.com, the free plan), a stack in the EU.
   Four values from it:

   | Value | Where |
   |---|---|
   | The stack's address | `https://<stack>.grafana.net` |
   | A service account token | In the stack: Administration, Users and access, Service accounts; role Admin |
   | A Synthetic Monitoring token | In the stack: Testing & synthetics, Synthetics, Config, Access tokens |
   | An access policy token with the one scope `metrics:write` | On grafana.com: the stack, Security, Access Policies |

3. **The checks' addresses.** The outside checks ask the load balancer
   directly, which takes Cloudflare's addresses only. Read those of the two
   locations, Frankfurt and Paris, from
   https://allowlists.grafana.com/synthetics , put them in
   `origin_checker_cidrs` in `envs/eu-south-1-prod/terraform.tfvars` (the list
   gives each with its `/32`) and apply. If they ever change, the `origin` check fails while the
   site is fine: that would page, so Grafana's list is worth a look when it
   does.
4. **The collector**, on the cluster. It asks for the `metrics:write` token
   (not shown; `--token-file <file>` reads a file). The address and the user
   number are on grafana.com, the stack, Prometheus, Details:

   ```sh
   export AWS_PROFILE=trovato-prod
   deploy/aws/scripts/setup-observability.sh https://prometheus-prod-NN-prod-eu-west-N.grafana.net/api/prom/push 1234567
   ```

   Run it again with no arguments after adding a site. It reads each server's
   `/metrics` by the site's own host name: a hosted network answers 404 to a
   request that names a server by its address.
5. **The rules and the checks.** The tokens are typed, never on the command
   line:

   ```sh
   export AWS_PROFILE=trovato-prod
   origin="$(kubectl --context trovato -n network get ingress trovato -o jsonpath='{.status.loadBalancer.ingress[0].hostname}')"
   aws sso login --profile trovato-management
   export AWS_PROFILE=trovato-management       # its state is kept there
   cd deploy/aws/observability
   export GRAFANA_URL=https://<stack>.grafana.net
   export GRAFANA_SM_URL=https://synthetic-monitoring-api-<region>.grafana.net   # eu-west-2, for one
   read -rs "GRAFANA_AUTH?Service account token: " && export GRAFANA_AUTH
   read -rs "GRAFANA_SM_ACCESS_TOKEN?Synthetic Monitoring token: " && export GRAFANA_SM_ACCESS_TOKEN
   read -rs "TF_VAR_pushover_app_token?Pushover application token: " && export TF_VAR_pushover_app_token
   read -rs "TF_VAR_pushover_user_keys?User keys, as [\"first\",\"second\"]: " && export TF_VAR_pushover_user_keys
   cat > observability.auto.tfvars <<EOF
   site_host      = "trovato.site"
   origin_host    = "$origin"
   morning_emails = ["you@example.com"]
   EOF
   tofu init -var-file=../state.tfvars
   tofu apply -var-file=../state.tfvars
   cd ../../..
   ```

   `GRAFANA_SM_URL` is the Synthetic Monitoring address of the stack's own
   region; Grafana's Synthetic Monitoring documentation lists one for each.
   Without it the provider asks another region, and the apply stops at a 403
   while it lists the probes.

   The prompts are zsh's; in bash write `read -rsp "Token: " GRAFANA_AUTH`.
   Commit `observability.auto.tfvars`: nothing in it is secret.
6. **Try it.** In Grafana: Alerting, Contact points, `page`, Test. It must ring
   through quiet hours. Then the same from AWS:

   ```sh
   export AWS_PROFILE=trovato-prod
   aws sns publish --topic-arn arn:aws:sns:eu-south-1:PROD_ACCOUNT_ID:trovato-page --message test
   ```

The rules are `observability/rules.yaml`. After a change:
`deploy/aws/scripts/test-observability.sh` runs them over made up outages, and
step 5's `tofu apply` puts them in Grafana.

What the free plan holds: 100,000 runs of the outside checks a month, of which
one host uses 96,360, and 10,000 series, of which the collector sends only
those a rule reads. A second host to check from outside needs the paid plan.

## 16. The status page

Upptime, in a public repository on GitHub: GitHub's machines check, its issues
are the incidents, its pages serve it. Nothing of it is on AWS or behind
Cloudflare (decision 12).

1. On GitHub, make the organization `trovato-status` (free), then open
   https://github.com/upptime/upptime, "Use this template", owner
   `trovato-status`, name `trovato-status.github.io`, public, **with all
   branches**. Its first two workflow runs fail: there is no token yet.
2. Give it a token: a fine-grained personal access token with the resource
   owner `trovato-status`, for that repository only, with Actions, Contents,
   Issues, Pages and Workflows read and write. It lasts a year at most, and the
   checks stop when it ends: put the date in your calendar, and do this step
   again before it. The command asks for the token and does not show it:

   ```sh
   gh secret set GH_PAT --repo trovato-status/trovato-status.github.io
   ```

3. Put our settings in it, and our schedule in its workflows. GitHub never
   started a workflow by the schedule that came with the template, although
   each was enabled and ran by hand: someone with write access has to commit a
   change to the `cron` line. Upptime writes the same times from our settings:

   ```sh
   gh repo clone trovato-status/trovato-status.github.io /tmp/trovato-status
   cp deploy/aws/observability/status-page/upptimerc.yml /tmp/trovato-status/.upptimerc.yml
   cd /tmp/trovato-status/.github/workflows
   while read -r file cron; do
     sed -E "s|^( *- cron: ).*|\1\"$cron\"|" "$file.yml" > /tmp/workflow && cp /tmp/workflow "$file.yml"
   done <<'EOF'
   uptime 3-58/5 * * * *
   graphs 17 0 * * *
   summary 27 0 * * *
   update-template 37 0 * * *
   site 17 1 * * *
   updates 17 3 * * *
   response-time 17 23 * * *
   EOF
   git commit -am "What to check, and when" && git push
   cd -
   ```

4. In Cloudflare, zone `trovato.site`: CNAME `status` to
   `trovato-status.github.io`, **DNS only** (grey cloud).
5. The repository's Settings, Pages, once the workflow "Setup CI" that the push
   started has passed: branch `gh-pages` (GitHub starts with `master`, which is
   not the page). The custom domain is `status.trovato.site`; if it was there
   before the record of step 4, remove it and add it again, or GitHub makes no
   certificate for it. Then tick "Enforce HTTPS", which takes some minutes to
   be offered.
6. Look: https://status.trovato.site , with every check up. Look again after
   half an hour: the repository's Actions, "Uptime CI", must list runs that
   say "Scheduled". Without them nobody notices an outage.

With Cloudflare's DNS down, look at the repository itself,
https://github.com/trovato-status/trovato-status.github.io : its first page has the
same table. https://trovato-status.github.io/ is no help then, since GitHub
sends it on to `status.trovato.site`.

To write a line during an outage: open the incident's issue in that repository
and comment.

## 17. Releases in our own registry

A release of Trovato is an image on GitHub's registry. With these three
variables set, the release workflow also copies it, digest unchanged, to
`trovato/release` in production's registry, and puts the builder image of
section 9 beside it. A deploy or an emergency build then needs neither GitHub
nor crates.io.

```sh
export AWS_PROFILE=trovato-prod
out="$(tofu -chdir=deploy/aws/envs/eu-south-1-prod output -var-file=../../state.tfvars -json install)"
gh variable set AWS_REGION --repo jeremyandrews/trovato --body eu-south-1
gh variable set AWS_ECR_REGISTRY --repo jeremyandrews/trovato --body "$(jq -r '.release_repositories.release | split("/")[0]' <<<"$out")"
gh variable set AWS_RELEASE_ROLE_ARN --repo jeremyandrews/trovato --body "$(jq -r '.ci_push_role_arns["jeremyandrews/trovato"]' <<<"$out")"
```

There is no key to store: AWS gives the workflow the role for an hour, by
GitHub's own token, and the role can push images and nothing else. Whoever can
push a `v*` tag can use it, so first restrict those tags in the repository's
Settings, Rules, Rulesets, as section 3, step 3 does for a site's. The next
`v*` tag fills it. The last 30 releases and 10 builders are kept, and a
release a site runs is kept in the site's own repository too.
