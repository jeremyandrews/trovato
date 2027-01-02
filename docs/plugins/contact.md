# Contact form

The `trovato_contact` plugin puts a contact form at `/contact`. A visitor, with
or without an account, writes a name, an email address, an optional subject and
a message, and the site mails it to its own address. A site wants it so people
can reach the owner without the owner publishing an email address.

**On by default:** no. The default applies only when a site first discovers the
plugin; turn it on or off at **Plugins** (`/admin/plugins`) or with
`trovato plugin enable trovato_contact` / `trovato plugin disable trovato_contact`.

## Configuring it

The plugin has no settings of its own. It needs two things from the site:

- **Somewhere to send mail.** The operator sets `SMTP_HOST` (and the other
  `SMTP_` variables) in the site's environment.
- **The site's address.** **Site email** at **Configuration, Site settings**
  (`/admin/config/site`). Every message goes there and nowhere else: the
  visitor cannot choose the recipient.

On a network of hosted sites each site's form mails that site's own address,
set by the site's owner on the same page of the site. A site that has not set
one inherits the network's, as it does the network's site name, and its
messages go to the network's address until it sets its own.

Each message is sent with the subject `[contact]` and the visitor's subject (or
"message from" and their name), and a body that starts with their name and
address. If the visitor ticks **Attach a copy of my message as a file**, the
message is also attached as `message.txt`. The visitor's address is the
message's Reply-To, so pressing Reply writes to them. The form refuses an
address that cannot be one (two addresses, or letters outside ASCII, say) and
asks the visitor to correct it.

The plugin keeps no copy of its own and there is no list of messages to read.
The site's mail queue holds each message until it is sent and then its text, its
attachment and the visitor's address for 7 more days, which the operator changes
with `MAIL_BODY_RETENTION_DAYS`
([Retention and personal data](../deployment/mail.md#retention-and-personal-data)).

The plugin may send 100 messages an hour by default; the operator changes that
with `TROVATO_RATE_LIMIT_MAIL` or the `rate_limit.mail` site setting.

## Permissions

- `access site-wide contact form`: see and send the form at `/contact`.

The first time the plugin is enabled, it grants this permission to anonymous
and authenticated users, so the form is open to everybody. Take it away from a
role at **People, Permissions** (`/admin/people/permissions`) to close the
form to that role.

## With nothing configured

The form shows and checks what the visitor typed. If the site has no SMTP host
or no site email, sending fails: the visitor sees "Your message could not be
sent. Please try again later." with their text kept in the form, and the
failure is written to the site's log. Nothing is sent and nothing is kept.
