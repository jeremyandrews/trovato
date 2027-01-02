# Mail: transport, DNS, limits and retention

Trovato queues every message it sends in the `mail_outbox` table, in the same
transaction as the event that caused it, and sends it from mail workers that
run inside every web process. A message ends **sent**, **failed** (with the
reason), **suppressed** (the address bounced or complained) or **cancelled**.
Nothing is dropped while the mail server is down: the workers retry with
backoff for about six hours. The design is in
[`docs/design/mail-queue.md`](../design/mail-queue.md).

## Transport

SMTP is the built in transport; a plugin can provide another (see
[mail through a plugin](mail-slot.md)). Mail is off until `SMTP_HOST` is set,
or a plugin transport is chosen;
with it unset, nothing is queued and the pages that would send mail say so.

| Setting | Default | Meaning |
|---|---|---|
| `SMTP_HOST` | unset | The relay. Unset turns mail off. |
| `SMTP_PORT` | 587 | |
| `SMTP_ENCRYPTION` | `starttls` | `starttls`, `tls` (implicit TLS, usually port 465), or `none` (local development only) |
| `SMTP_USERNAME`, `SMTP_PASSWORD` | unset | Credentials, when the relay wants them |
| `SMTP_FROM_EMAIL` | `noreply@localhost` | The network's sending address. Its domain is the sending domain below. |

Connections are pooled and reused. A command that gets no answer for 30
seconds fails and is retried later.

## When the site is misconfigured

Two settings are read at startup and make a public site misbehave without
stopping it: `SITE_URL` unset or naming a loopback host (it defaults to
`http://localhost:$PORT`), and no mail transport (no `SMTP_HOST`, and no
provider chosen with `SLOT_MAIL_TRANSPORT`). A third, `SMTP_FROM_EMAIL` on a
`localhost` domain, is only a warning row on the status report.

When a request reaches the site at a name other than `localhost`, a
`*.localhost` name or a loopback or unspecified IP address:

- administrators who hold `administer site` see a banner on every admin page,
  naming the setting and the fix;
- visitors see a short notice above the registration and password reset forms,
  and above a plugin's form when the plugin declares the `mail` host interface;
- account mail (registration verification, password reset, email change
  verification, the new account notice) is not sent while `SITE_URL` is
  loopback, since its links could not open; the password reset page then says
  the site cannot send email instead of that a link was sent, and the same
  words for every address, so it still reveals nothing about which accounts
  exist.

A developer at `http://localhost:3000` sees none of this. `/admin/reports/status`
lists "Site address" and "Outgoing email" whatever host asked, and the operator
`/health` body carries them under `services.configuration`; neither changes the
probe's status. The settings are read once, so the banner and notices clear when
the setting is fixed and the server restarted. In `host` tenant mode the check
is on the network's `SITE_URL` and mail transport, since account mail on every
site uses them; the banner shows on every site's admin pages and says the
server's operator sets it.
## Workers

| Setting | Default | Meaning |
|---|---|---|
| `MAIL_WORKERS` | 2 | Worker tasks per web process. With two or more, the first sends only transactional mail (verification, password reset, notifications), so it never waits behind a newsletter. |
| `MAIL_BATCH` | 10 | Messages one claim takes on the general lane |
| `MAIL_POLL_SECS` | 2 | How often an idle worker looks for due mail; queueing a message wakes a worker at once |
| `MAIL_MAX_ATTEMPTS` | 12 | Attempts before a message is failed; with the backoff (30 seconds doubling to an hour, with jitter) that is about six hours |
| `MAIL_CLAIM_LEASE_SECS` | 300 | How long a claimed message is held before another process may take it, if its worker died (at least 60). A worker starts no send after half the lease, and puts the rest of its batch back. |

A permanent refusal (an SMTP 5xx answer about the recipient or the message)
fails the message at once. Authentication failures (530, 534, 535, 538) are
retried like an outage, so a wrong password does not fail every queued
message. On SIGTERM the workers stop taking mail, finish the message in
flight and put back what they had claimed.

Delivery is at least once: if a process dies after the server accepted a
message and before the row was marked, the message goes again after the
lease. Every message carries `Message-ID: <outbox-<id>@<sending domain>>`, the
same on every attempt, so the provider and the receiver can drop the copy.

## DNS for the sending domain

The sending domain is the domain of `SMTP_FROM_EMAIL`. Every site sends from
it, under its own name (`"My Site" <noreply@mail.example.net>`), with
`Reply-To` set to the site's own address when it has one. Before sending real
mail, publish these records. Your provider gives the exact values.

- **SPF**, a TXT record on the sending domain naming the hosts allowed to send
  for it. For example: `v=spf1 include:mailgun.org ~all`.
- **DKIM**, a TXT record at the selector the provider gives (for example
  `k1._domainkey.mail.example.net`) holding its public key. The provider signs
  each message with the private key.
- **DMARC**, a TXT record at `_dmarc.mail.example.net`, for example
  `v=DMARC1; p=quarantine; rua=mailto:dmarc-reports@example.net`. Start with
  `p=none` and read the reports for a week before you tighten it.
- A **return path** (bounce) domain, a CNAME the provider gives, so SPF aligns.

Bulk mail (mail from a plugin to members, and later newsletters) carries
`List-Unsubscribe` and `List-Unsubscribe-Post: List-Unsubscribe=One-Click`.
Gmail requires one click unsubscribe of senders of more than 5,000 messages a
day.

## Limits

One site must not burn the network's sender reputation. The workers count what
each site sent and hold, not drop, what is over a limit. A held message stays
queued with the reason on it and goes when the window allows.

| Setting | Default | Counts |
|---|---|---|
| `MAIL_SITE_HOURLY_LIMIT` | 1000 | bulk mail per site per hour |
| `MAIL_SITE_DAILY_LIMIT` | 5000 | bulk mail per site per 24 hours |
| `MAIL_SITE_TRANSACTIONAL_HOURLY_LIMIT` | 500 | transactional mail per site per hour |
| `MAIL_NETWORK_HOURLY_LIMIT` | 20000 | bulk mail for the whole network per hour; transactional mail is never held by it |

0 means no limit. To give one site different limits, name it by its machine
name:

```bash
trovato mail limits                      # list the sites by machine name
trovato mail limits some_site --hourly 200 --daily 1000 --transactional-hourly 100
trovato mail limits some_site            # show what applies, and where it comes from
trovato mail limits some_site --clear    # back to the network defaults
```

A limit not given keeps what the site had, and 0 means no limit for that
site. The defaults it shows are the `MAIL_SITE_*` settings of the shell it
runs in, so run it with the servers' settings. The change is written to the
site log. Workers apply new limits within a minute; mail already held goes
when its one minute hold ends, so within about two. These are network settings, so they are on the command line of the
network's operator rather than on any one site's admin pages.

The request rate limit buckets (`mail`, `mail_users`, `mail_recipient`,
`reset_mail`, `recovery`, and for plugins that mail addresses `mail_addresses` and
`mail_address`) still apply before a message is queued. `reset_mail` allows 3
password resets an hour to one address on one site; each site of a network counts
its own.

### Letting a plugin mail an address it supplies

A booking plugin that confirms to the guest, or a form plugin that thanks its
submitter, needs to mail an address that belongs to no account. That is
`mail.send-to-address`, and it takes two grants, so that installing a plugin
never makes the site a relay:

1. The plugin's manifest declares `mail_addresses = true` under
   `[capabilities]`.
2. You name the plugin in the server setting, a comma separated list of plugin
   machine names. It is empty by default, and an empty entry or one that is not a machine
   name stops the server at startup:

```
PLUGIN_MAIL_ADDRESS_ALLOW=booking,contact_form
```

Granting it lets that plugin mail any address, within two buckets: 200
messages an hour per plugin (`mail_addresses`) and 5 an hour per plugin and
recipient (`mail_address`). Change them like any bucket, with
`TROVATO_RATE_LIMIT_MAIL_ADDRESSES` and `TROVATO_RATE_LIMIT_MAIL_ADDRESS`.
A plugin missing either grant gets one refusal code, so it cannot probe your
setting. The message is plain text, goes through the outbox from the site's
`from` address, and ends with a footer naming the site and saying the reader
may ignore it. It is transactional, so it carries no unsubscribe link, and a
hard bounce still suppresses the address. Logs name the plugin and the first 12
hex characters of a hash of the address, never the address. If the counters
(Redis) cannot be read, the call is refused rather than sent unbounded.

## Bounces and complaints

Suppression is network wide: an address that hard bounced for one site is not
mailed by any. A hard bounce stops all mail to the address; a spam complaint
stops bulk mail only, so the member can still reset their password.
`trovato mail suppressed <address>` says whether an address is on the
suppression list, and why.

The provider reports bounces and complaints to Trovato through a signed
webhook. Mailgun is the one supported today (`docs/design/mail-queue.md` §3
says why).

### Mailgun webhook setup

1. In the Mailgun dashboard, open **Settings → Webhooks** (on older dashboards
   **Sending → Webhooks**), choose the sending domain, and copy the **HTTP
   webhook signing key**. Set it on every web server and restart them:

   ```sh
   MAIL_WEBHOOK_SIGNING_KEY=<the HTTP webhook signing key>
   ```

   Without it, `POST /mail/webhook/mailgun` answers 404, as it does on a site
   with no mail configured.
2. On the same page, add `https://<your site>/mail/webhook/mailgun` to the
   **Permanent Failure** and **Spam Complaints** events. Other events are
   acknowledged and ignored, so adding them does no harm.
3. Press **Test webhook** on the Permanent Failure event. Mailgun shows the
   answer: 200 means the signature checked. A test event names a message
   Trovato never sent, so it changes no message but does suppress the test
   address; remove it afterwards on the suppression page (below).

Every request must carry Mailgun's signature: the hex HMAC-SHA256 of its
`timestamp` and `token` under the signing key, compared in constant time. A
timestamp more than five minutes from the server's clock is refused, so keep
the servers on NTP. A token is remembered in Redis for fifteen minutes, and a
second request with it changes nothing once the first is recorded; while
the first is still being recorded the second gets 503 and Mailgun retries.

| Answer | Meaning | Mailgun |
|---|---|---|
| 200 | recorded, ignored (another event type), or already recorded | done |
| 401 | bad signature, or a timestamp outside five minutes | retries; check the key and the clock |
| 404 | no `MAIL_WEBHOOK_SIGNING_KEY`, or no mail configured | retries |
| 406 | not a Mailgun event, or no usable recipient | does not retry |
| 503 | Redis or the database failed, or the same event is still being recorded | retries |

The webhook has its own rate limit bucket, `mail_webhook`, 600 requests a
minute per client IP (`TROVATO_RATE_LIMIT_MAIL_WEBHOOK` changes it), so a
burst of bounces after a large send is not refused as form spam.

A permanent failure fails the message it names, by its `Message-ID`
(`outbox-<id>@<sending domain>`) and only when it was sent to the reported
address, with "hard bounce: <code> <reason>", and suppresses the address.
When Mailgun's reason says it did not deliver for a reason of its own
(`suppress-unsubscribe`, `suppress-complaint`, `old` when it gave up
retrying, `espblock`), the message fails with "not delivered: <reason>" and
the address is not suppressed as a bounce (`suppress-complaint` records a
complaint). A complaint stamps the message, leaves it sent and suppresses
bulk mail. A hard bounce replaces an earlier complaint on the list;
nothing replaces a hard bounce or an address added by hand.

## The mail log pages

Under **Reports** in the admin menu:

- **Mail log**, `/admin/reports/mail` (`administer site`): every message on
  the network, newest first, filtered by status, kind, site, category and
  recipient address, with a count per status. A message's page shows its
  headers, its body (the place of a reset link or code marked, never the
  secret), its attempts and its last error. **Retry** puts a failed or
  cancelled message back in the queue with its attempts reset; **Cancel**
  takes a queued message out. A message whose body retention cleared cannot
  be retried.
- **Suppressed addresses**, `/admin/reports/mail/suppressions`
  (`administer site`, linked from the mail log): the network list, with
  **Remove** on each address and a form to suppress one by hand.
- **Site mail**, `/admin/mail`: a site owner's view of their own site's log,
  without message bodies and without the suppression list. It takes the
  `view own site mail` permission and an active membership of the site the
  request is for: the site its host name resolves to
  (`TENANT_RESOLUTION_METHOD=host`, see
  [`hosted-tenancy.md`](hosted-tenancy.md)), or the main site on a single
  site install. `trovato site create <name> --owner <user>` makes the owner an
  account of the site, and a member.

  An administrator passes both checks. No sender tags mail with its site
  yet, so every message is the main site's: an owner of the main site
  sees the whole network's account mail (recipients, subjects, errors), and
  every account that existed when the `user_tenant` table was created is
  already an active member of the main site. Grant `view own site mail` to
  network staff only.

Screenshots: `docs/images/bg18/`.

`suppress` stops all mail to the address from every site, as a hard bounce
does; an address already on the list for a complaint (bulk mail only) is
widened to all mail. `unsuppress` takes it off the list again, whatever put it
there. Both are written to the site log with the address masked
(`s***@example.com`), so the log is not a second copy of the list.

## Retention and personal data

`mail_outbox` holds each recipient's address, the subject and the body, which
may quote a comment or a member's name, and for a contact message the address
of the visitor who wrote it. Cron clears the bodies and those addresses of finished
messages after `MAIL_BODY_RETENTION_DAYS` (default 7) and deletes finished
messages after `MAIL_LOG_RETENTION_DAYS` (default 90). Reset links,
verification links and recovery codes are never stored: the worker mints them
when it sends, and the stored body holds a marker in their place.

## Watching it

```sql
-- What is waiting, failing or held, per site.
SELECT tenant_id, kind, status, count(*), max(last_error), max(held_reason)
FROM mail_outbox
WHERE status IN ('queued', 'sending', 'failed')
GROUP BY 1, 2, 3;
```

`/metrics` exposes `trovato_circuit_breaker_email` (0 closed, 1 open, 2 half
open); `/health` lists the breaker as `email_smtp`.
