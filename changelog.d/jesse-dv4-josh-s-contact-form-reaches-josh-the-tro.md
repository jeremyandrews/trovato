A message sent through a hosted site's contact form now reaches that site's own
address, not the network's, and pressing Reply on it writes to the visitor.

The `send-to-site-contacts` host function read the network's `site_mail`
whatever site the call was made for, although a site could already hold an
address of its own and its mail already used it as the Reply-To. It now reads
the address of the site in the request's or job's scope, the way other host
functions learn their site, so a call from a site's queue job or cron work goes
to that site too. A site with no address of its own still inherits the
network's. The notice of a new account made on a site had the same fault and
now goes to the site's address as well.

The request to `send-to-site-contacts` may carry an optional `reply_to`, one
plain mailbox that becomes the message's Reply-To and is never sent to; the
kernel refuses any other value, and `send-to-user` and `send-to-address` refuse
the field. The SDK adds `mail_send_to_site_contacts_with_reply_to`, and
`trovato_contact` passes the visitor's address, and its form now refuses an
address that could not be replied to. The address is stored on the
outbox row (a new nullable `mail_outbox.reply_to` column) and cleared with the
body by retention.
