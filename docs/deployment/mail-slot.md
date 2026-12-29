# Mail through a plugin: the `mail.transport` slot

SMTP is the built in mail transport. A plugin can provide another, for a site
that needs an HTTP mail API (for delivery status, or because its host blocks
SMTP). The design is in [`docs/design/slots.md`](../design/slots.md).

## Choosing

Only the operator chooses, in the server's environment, and the server must be
restarted to change it. No plugin, admin form or config import can.

| Setting | Default | Meaning |
|---|---|---|
| `SLOT_MAIL_TRANSPORT` | `builtin` | `builtin` (SMTP), `plugin:<machine name>`, or a comma separated chain such as `plugin:trovato_mail_postmark,builtin`. A provider at most once. |
| `SLOT_MAIL_TRANSPORT_BULK` | what `SLOT_MAIL_TRANSPORT` resolves to | The chain for bulk mail (a message with an unsubscribe address). Every other message uses `SLOT_MAIL_TRANSPORT`. |

With neither set, nothing changes: mail goes through SMTP, and only when
`SMTP_HOST` is set. When a plugin is chosen, `SMTP_HOST` is no longer required;
`SMTP_FROM_EMAIL` is still the `From` address for every provider. A chain that
names `builtin` while `SMTP_HOST` is unset leaves SMTP out, with a warning.

A plugin that is chosen must be installed and enabled, must offer the slot
(`[slots] provides = ["mail.transport"]` in its manifest) and must implement
`tap_slot_mail_transport`, or the server refuses to start and says which. The
plugin cannot be disabled from the admin or with `trovato plugin disable` until
the setting is changed. A plugin that offers the slot but is not chosen is loaded
as usual and its slot tap is never called; the startup log says so once. An enabled
plugin refused for its name ([plugin names](../plugin-development.md#plugin-names))
stops no start; the slot does not work until that is put right.

## Fallback

In a chain the next provider is tried only when the previous one is certain it did
not accept the message: a plugin's `temporary` answer, its circuit breaker open, or
for SMTP a failure before the message was taken (connection, TLS, authentication, a
4xx reply). Anything uncertain (a trap, a timeout, unreadable output) ends the
attempt as a temporary failure and the queue retries it later from the top of the
chain, so one attempt never reaches two providers (delivery stays at least once). A permanent failure stops the chain.

The provider that accepted a message is recorded on its `mail_outbox` row and shown
in the mail log (`/admin/reports/mail`) as `via builtin` or `via plugin:<name>`.

## Postmark

`plugins/trovato_mail_postmark` sends through the Postmark HTTP API. It is
disabled by default. To use it:

1. Enable it (`trovato plugin enable trovato_mail_postmark`).
2. Set the site variable `plugin.trovato_mail_postmark.server_token` to the
   server token. It is a secret: `trovato config export` writes
   `env:TROVATO_SECRET_VARIABLE_PLUGIN_TROVATO_MAIL_POSTMARK_SERVER_TOKEN_VALUE` and
   not the value.
3. Optionally set `message_stream` (default `outbound`).
4. Set `SLOT_MAIL_TRANSPORT=plugin:trovato_mail_postmark` (or the chain with
   `builtin` after it) and restart.

Postmark's answers map as: HTTP 200 with `ErrorCode` 0 is accepted; a bad or
missing token, 429 and any 5xx are temporary (a wrong token
does not discard queued mail); a transport failure, or a 200 whose body is not a
Postmark answer, may have reached Postmark, so it is retried without trying the
next provider; a 422 that refuses the recipient or the message
(error codes 300, 402, 403, 406, 411) is permanent. The plugin declares the `http`,
`logging` and `variables` host interfaces and nothing else. Outbound HTTP is the
kernel's usual fenced client.

## When the bulk chain has no provider

If `SLOT_MAIL_TRANSPORT_BULK` names only `builtin` and `SMTP_HOST` is not set,
bulk mail is held and retried with the reason `no provider is available for
mail.transport.bulk`. It is never sent through the plugin chosen for the main
chain, because the operator did not choose that for bulk.
