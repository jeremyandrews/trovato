# Text messages through Twilio

The `trovato_message_twilio` plugin sends the site's text messages (SMS)
through Twilio's Messages API. It fills the kernel's `message.send` slot.
Without a provider in that slot, the site cannot send a text message at all.

**On by default:** no. The default applies only when a site first discovers
the plugin; turn it on or off at **Plugins** (`/admin/plugins`) or with
`trovato plugin enable trovato_message_twilio` /
`trovato plugin disable trovato_message_twilio`.

## Configuring it

Enabling the plugin does not send anything through it. The operator chooses
the provider in the server's environment and restarts the server:

```sh
SLOT_MESSAGE_SEND=plugin:trovato_message_twilio
```

While it is chosen, the server refuses to start if the plugin is not enabled,
and the plugin cannot be disabled until the setting is changed. The kernel's
own limits apply to every provider: `MESSAGE_DAILY_LIMIT` (default 200 a day),
`MESSAGE_RECIPIENT_HOURLY_LIMIT` (default 5 an hour), `MESSAGE_MAX_ATTEMPTS`
(default 12) and `MESSAGE_SENDER`, which, when set, is used as the sender in
place of the plugin's `from`.

The plugin has no settings screen: its manifest declares no settings. It reads
three site variables, set through a config import:

- `plugin.trovato_message_twilio.account_sid`: the account SID (`AC...`).
- `plugin.trovato_message_twilio.auth_token`: the auth token. It is a secret:
  a config file carries
  `env:TROVATO_SECRET_VARIABLE_PLUGIN_TROVATO_MESSAGE_TWILIO_AUTH_TOKEN_VALUE`,
  you set that environment variable, and `trovato config import <directory>`
  stores it. An import never replaces a token the site already holds.
- `plugin.trovato_message_twilio.from`: a Twilio number in E.164 form, or a
  Messaging Service SID starting `MG`.

Test it with `trovato message send +14155550100 "Hello"`.

## Permissions

The plugin declares no permissions.

## With nothing configured

While `SLOT_MESSAGE_SEND` does not name it, the plugin is never called and
every send is refused with "no message provider configured". Chosen with no
SID or token, or no sender, it sends nothing and answers that the message was
not accepted: a chain moves on to the next provider, and with Twilio alone the
message is retried with backoff until `MESSAGE_MAX_ATTEMPTS`, then marked
failed.

## More

- [Text messages through a plugin](../deployment/message-slot.md): sending,
  limits, fallback, privacy and how Twilio's answers are treated.
- [Provider slots](../design/slots.md): the design.
