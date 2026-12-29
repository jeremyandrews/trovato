# Text messages through a plugin: the `message.send` slot

The kernel can send short text messages (SMS, or a chat gateway) through a
provider plugin the operator chooses. With no provider chosen, nothing is sent
and every send is refused. The design is in
[`docs/design/slots.md`](../design/slots.md).

## Choosing

Only the operator chooses, in the server's environment, and the server must be
restarted to change it. No plugin, admin form or config import can.

| Setting | Default | Meaning |
|---|---|---|
| `SLOT_MESSAGE_SEND` | `builtin` | `builtin` (refuses every send), `plugin:<machine name>`, or a comma separated chain such as `plugin:trovato_message_twilio,plugin:other_sms`. A provider at most once. |
| `MESSAGE_DAILY_LIMIT` | `200` | Messages one site may queue per 24 hours. 0 means no limit. |
| `MESSAGE_RECIPIENT_HOURLY_LIMIT` | `5` | Messages to one recipient per hour. 0 means no limit. |
| `MESSAGE_SENDER` | unset | The sender id handed to the provider: a number or an alphanumeric id the vendor has approved. Unset, the provider uses its own configured sender. |
| `MESSAGE_MAX_ATTEMPTS` | `12` | Attempts before a message is marked failed. |

With `SLOT_MESSAGE_SEND` unset or `builtin`, nothing changes for the site and
no message worker runs. A plugin that is chosen must be installed and enabled,
must offer the slot (`[slots] provides = ["message.send"]`), must implement
`tap_slot_message_send` and must not declare the `db`, `mail` or `message` host
interfaces, or the server refuses to start and says which. The plugin cannot be
disabled until the setting is changed. An enabled
plugin refused for its name ([plugin names](../plugin-development.md#plugin-names))
stops no start; the slot does not work until that is put right.

## Sending

- An operator tests the slot with `trovato message send <to> <body>`. It queues
  the message; the running server's message worker sends it.
- A plugin that declares the `message` host interface calls `message-send`
  (`host::message_send`).

Both go through one path (`MessageService`), which refuses, before anything is
queued: a send with no provider ("no message provider configured"); a recipient
that does not normalise to E.164 (a leading `+` or `00`, then 7 to 15 digits);
an empty body or one over 1600 characters; a send past the daily cap; a send past
the recipient's hourly cap. The caps count every message queued in the window,
whatever happened to it, because a looping plugin costs real money.

The queue is `message_outbox`. A row records the number, the body, who asked
(`origin`: `cli` or `plugin:<name>`), the sender id, the provider that accepted it
(`sent_via`) and that provider's own id (`provider_reference`). Finished bodies are
cleared after seven days and rows deleted after ninety.

## Fallback

As for mail: the next provider is tried only when the previous one is certain it
did not accept the message (a `temporary` answer, an open circuit breaker). Anything
uncertain (a trap, a timeout, unreadable output) ends the attempt and the queue
retries it later from the top of the chain, with backoff, so one attempt never
reaches two providers. A permanent refusal stops the chain. Delivery is at least
once: the `message_id` is stable across retries so a provider can deduplicate.

## Privacy

The recipient's number and the message go to the vendor you choose, and are kept in
`message_outbox` as above. Say so in the site's privacy notice. SMS is not used for
sign in or recovery codes: it can be intercepted.

## Twilio

`plugins/trovato_message_twilio` sends through Twilio's Messages API. It is
disabled by default. To use it:

1. Enable it (`trovato plugin enable trovato_message_twilio`).
2. Set the site variables `plugin.trovato_message_twilio.account_sid`,
   `plugin.trovato_message_twilio.auth_token` and `plugin.trovato_message_twilio.from`
   (a Twilio number in E.164, or a Messaging Service SID starting `MG`). The auth
   token is a secret: `trovato config export` writes an `env:` reference and not
   the value.
3. Set `SLOT_MESSAGE_SEND=plugin:trovato_message_twilio` and restart.
4. Check it with `trovato message send +14155550100 "Hello"`.

Twilio's answers map as: any 2xx is accepted (the message SID is kept as the
reference); a bad token (401), 429 and any 5xx are temporary; a 400 whose error
code refuses the number or the content (21211, 21214, 21217, 21408, 21602, 21610,
21612, 21614, 21617, 21619) is permanent, and any other 400 (an invalid sender, an
unverified number) is temporary, so queued messages are not discarded for a
setting the operator can fix; a transport failure may have reached Twilio, so it is
retried without trying the next provider. `MESSAGE_SENDER`, when set, is used as
the sender in place of `from`. The plugin declares the `http`, `logging` and
`variables` host interfaces and nothing else.
