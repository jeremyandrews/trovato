# Data retention

This page states how long Trovato keeps each kind of personal data, which
setting changes that, and what deleting an account does to it. It is the
operator's reference for a privacy notice and for questions about backups.

Every default below is read from the code. A number you set in the
environment is read when the server starts, so restart it after a change; a number
you change in the admin screens is read by cron on its next run. Cron runs by itself
every five minutes ([INSTALL.md](../../INSTALL.md#cron)).

## What is kept, for how long

| Kind of data | Where it lives | Default retention | Setting that changes it | What deleting the account does |
|---|---|---|---|---|
| Accounts | The users table: name, email address, display name, password hash, timezone, roles, consent fields | Until the account is deleted | None | The account and its roles, passkeys, API tokens, recovery codes, linked sign in providers and mail preferences are deleted. |
| Content | Items the member authored | Until deleted, unless the item has a retention window | `retention_days` on an item (needs the `set item retention` permission), and the member's own default on their account page | Authored items are deleted, through the same path as a manual delete. |
| Revisions | Past versions of items | As long as the item, unless the revision has a retention window | The same window, copied to each new revision | Revisions of deleted items go with them. A member's revisions on items that survive stay in the history under the anonymous author. |
| Comments | Comments the member wrote | Until deleted | None | A comment with replies becomes an empty placeholder so the thread holds. Other comments are deleted. |
| Files | Uploads the member owns | Until deleted | None | Deleted, even when another member used one in an item. Storage removals that fail are retried by cron. |
| Sessions | Redis, one entry per signed in browser | 24 hours after the last request | None | All the account's sessions are ended before the deletion starts. |
| Security audit log | Kernel security events: sign ins, password and role changes, account deletion | 365 days | `SECURITY_AUDIT_RETENTION_DAYS` | The account's id is cleared from its rows. The deletion event itself is kept under a hashed subject. |
| System log | The site log at `/admin/reports/log`: warnings, errors, sign ins, plugin and config changes | 30 days, and at most 100,000 rows | `SYSTEM_LOG_RETENTION_DAYS` and `SYSTEM_LOG_MAX_ROWS` | Not changed. Rows are not tied to an account by id and age out on their own. |
| Kernel audit log | Content audit events written by the audit log plugin | 90 days | None. The 90 days is fixed in cron. | Pseudonymized by default, or erased, as the network administrator chooses under Site settings, Plugin audit records after account deletion. |
| Mail outbox bodies | The text, HTML and attachments of finished messages | 7 days after the message finished | `MAIL_BODY_RETENTION_DAYS` | Messages still waiting to be sent to the account's email address are deleted. Finished messages keep their body until the window ends. |
| Mail log | The outbox rows: recipient, subject, status | 90 days after the message finished | `MAIL_LOG_RETENTION_DAYS` | Rows of messages still waiting are deleted. Finished rows stay until the window ends. |
| Mail suppression list | Addresses that hard bounced, complained, or an administrator blocked | Until an administrator removes the address | `trovato mail unsuppress` | Kept: it exists to stop further delivery to that address. |
| Search analytics | Daily counts of searches and terms, with no account id | 90 days | `analytics_retention_days` in the search settings | Nothing to delete: the counts name no account. |
| AI usage log | Token and cost records per request, with the account id | No automatic expiry | None | The account's rows are deleted. |
| Export archives | The data archive a member requested for themselves | 168 hours | `DATA_EXPORT_RETENTION_HOURS` | The archive jobs and their stored parts are deleted. |
| Exports of a listing | The file of a gather's rows that somebody asked for | Until it is downloaded, once, or 24 hours | None. The 24 hours are fixed. | An export the account asked for is gone. One that somebody else asked for before the deletion can still be downloaded, with what they could see then. |
| Tool calls | The `tool_invocation` table: who called which tool, when and with what input | 90 days | `tools.audit_retention_days` in the site configuration | The account is cleared as the caller. The input stays: the id of the deleted account in it, and what other people typed. |
| Pages not found | The `not_found_log` table: addresses that had no page, and how often they were asked for | 90 days after the last request, and a limited number of rows | The settings of the report at `/admin/reports/page-not-found` | Not changed. An address with the account's name in it stays until the window ends. |
| Group invitations | A relationship of state invited in a group, with its expiry and the inviting member, never an address (the notification mail is an ordinary mail outbox row, under the two mail rows above) | Until it expires (14 days by default, `invite_expiry_days` on the group type), then deleted by cron within a few ticks | `invite_expiry_days` | Deleted with the account. |
| Erasure ledger | The bare id of each deleted account and the time | 400 days | `ERASURE_LEDGER_RETENTION_DAYS` | This is what deletion appends to. It holds nothing else. |

Where a row says a retention window "ages out", cron removes it. An item or
revision with no window is never touched by retention, and a site that never
sets one sees no change.

## Item and revision retention

An item with `retention_days` set is deleted that many days after its created
time. Cron finds expired items in batches and deletes each one through the
ordinary delete path, as the system, so plugins hear the delete tap and the
alias, search entry, embeddings and caches are cleaned up exactly as for a
manual delete.

A revision carries the window its item had when it was written. Cron deletes a
past revision once its own window has passed, and never deletes an item's
current revision. Changing an item's window changes the revisions made after
the change; revisions already written keep the window they were written with,
because revisions are immutable.

A member can set a default under My account: delete what I post after a number
of days, or leave it empty to keep it. New items the member creates take it
unless the item form sets a window of its own. Changing the default does not
change items already posted, and the account page says so.

## Backups

Trovato does not back up your data. Backups are the operator's, and they are
outside what the kernel can delete from.

- A backup taken before an account was deleted still holds that account, its
  content and its mail log. It keeps them until the backup itself expires, so
  set your backup expiry with that in mind and say so in your privacy notice.
- Restoring such a backup brings the deleted account back.
- Right after any restore, run `trovato user replay-erasures`. It deletes again,
  through the ordinary account deletion, every account in the erasure ledger
  that exists in the restored database, and prints each id it deleted.
- The ledger lives in the database, so restoring a backup replaces it with the
  backup's copy, which lacks every account deleted since. Before restoring over
  a live database, save its `erased_account` table with your database's own
  dump tool, and load it back after the restore, before you run the command.
  When the backup is of a release whose ledger did not name the site yet, run
  `trovato migrate` on the restored database before you load it back;
  `deploy/aws/scripts/restore-site.sh` needs no such step.
  If the live database is already lost, no copy of the later entries exists:
  take a separate, frequent dump of only the `erased_account` table (it holds
  bare ids, each with the site the account was of, so it is small and holds no
  personal data) and keep it as long as
  your oldest backup, so a disaster restore still has the ledger.
  Keep `ERASURE_LEDGER_RETENTION_DAYS` longer than the age of your oldest backup.
  The default is 400 days. An id older than that is dropped by cron and cannot
  be replayed.
- Items and revisions deleted by a retention window are not in the ledger.
  A restore brings them back until cron finds them expired again. Each cron run
  deletes a bounded number of items and past revisions, so a large restore
  may take several runs to clear.

Replay deletes the restored account together with its content, whether the
account was originally deleted with its content or an administrator chose to
reassign it: the ledger holds only the id, and the person's erasure covers
what the restored database holds under that account.

## Related

- [Deleting an account](../privacy/account-deletion.md)
- [Command line reference](../cli-reference.md)
- [Mail](mail.md), for the outbox and the suppression list.
