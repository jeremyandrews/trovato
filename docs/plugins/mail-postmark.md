# Mail through Postmark

The `trovato_mail_postmark` plugin sends the site's mail through Postmark's
HTTP API instead of SMTP. Use it when your host blocks SMTP, or when you want
Postmark's delivery reporting. It fills the kernel's `mail.transport` slot.

**On by default:** no. The default applies only when a site first discovers
the plugin; turn it on or off at **Plugins** (`/admin/plugins`) or with
`trovato plugin enable trovato_mail_postmark` /
`trovato plugin disable trovato_mail_postmark`.

## Configuring it

Enabling the plugin does not send any mail through it. The operator chooses
the slot's provider in the server's environment and restarts the server:

```sh
SLOT_MAIL_TRANSPORT=plugin:trovato_mail_postmark          # Postmark only
SLOT_MAIL_TRANSPORT=plugin:trovato_mail_postmark,builtin  # Postmark, then SMTP
```

`SLOT_MAIL_TRANSPORT_BULK` chooses the provider for bulk mail (a message with
an unsubscribe address) and follows `SLOT_MAIL_TRANSPORT` while unset.
`SMTP_FROM_EMAIL` stays the `From` address. While the plugin is chosen, the
server refuses to start if it is not enabled, and the plugin cannot be
disabled until the setting is changed.

The plugin has no settings screen: its manifest declares no settings. It reads
two site variables, set through a config import:

- `plugin.trovato_mail_postmark.server_token`: the Postmark server API token.
  It is a secret, so a config file carries a reference, never the value.
- `plugin.trovato_mail_postmark.message_stream`: the Postmark message stream.
  Default `outbound`.

For the token, write `variable.plugin.trovato_mail_postmark.server_token.yml`
in a config directory:

```yaml
key: plugin.trovato_mail_postmark.server_token
value: env:TROVATO_SECRET_VARIABLE_PLUGIN_TROVATO_MAIL_POSTMARK_SERVER_TOKEN_VALUE
```

then set that environment variable to the token and run
`trovato config import <directory>`. An import never replaces a token the site
already holds.

## Permissions

The plugin declares no permissions.

## With nothing configured

While `SLOT_MAIL_TRANSPORT` does not name it, the plugin is never called and
mail goes through SMTP as before. Chosen with no token, it sends nothing and
answers that the message was not accepted: a chain moves on to the next
provider, and with Postmark alone the mail queue retries the message later,
up to `MAIL_MAX_ATTEMPTS` (12) attempts. Every message sent is shown in the
mail log (`/admin/reports/mail`) with the provider that took it.

## More

- [Mail through a plugin](../deployment/mail-slot.md): choosing, fallback and
  how Postmark's answers are treated.
- [Provider slots](../design/slots.md): the design.
