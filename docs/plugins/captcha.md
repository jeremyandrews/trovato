# CAPTCHA

The `trovato_captcha` plugin checks a Cloudflare Turnstile token when a form is
submitted, so a site can refuse a submission that a bot made. It is the
server half of a CAPTCHA: it verifies a token with Cloudflare, and refuses the
form when Cloudflare says the token is not good.

**On by default:** yes. The default applies only when a site first discovers
the plugin; turn it on or off at **Plugins** (`/admin/plugins`) or with
`trovato plugin enable trovato_captcha` / `trovato plugin disable trovato_captcha`.

## What it does today

On every form submission that runs the form validation taps, the plugin looks
for a `cf-turnstile-response` value:

- No value: the submission passes. The plugin does nothing.
- A value, but no secret key set: the submission passes, and a warning that the
  key is not configured is written to the site log.
- A value and a secret key: the plugin asks Cloudflare's siteverify endpoint.
  A good token passes. A bad one, an unreadable answer, or Cloudflare being
  unreachable refuses the form with a message asking the visitor to try again.

Nothing draws the Turnstile widget yet: no form shows it, so no form sends a
token, and a site sees no change with the plugin on. The widget, and a check
that refuses a form when no token arrives, are planned.

## Configuring it

An administrator opens **Plugins, CAPTCHA, Settings**
(`/admin/plugins/trovato_captcha/settings`), which has one setting:

- **Turnstile secret key**: the secret from the Cloudflare Turnstile dashboard.
  It is stored as a secret: the screen never shows it back, and config export
  leaves it out.

Outbound requests go to `https://challenges.cloudflare.com`, a public address,
so no `PLUGIN_HTTP_PRIVATE_ALLOW` entry is needed.

## Permissions

- `administer captcha`: declared, and checked by nothing yet. Its description
  says it configures CAPTCHA settings and bypasses the CAPTCHA, but the
  settings screen is open to administrators only, and the token check runs
  for everyone, holders of this permission included.

## With nothing configured

Nothing changes on any form. With no secret key and no widget, every
submission passes exactly as it would with the plugin off.

## Turning it off

A site that wants no CAPTCHA at all, such as the tutorial's Ritrovo, turns it
off:

```bash
trovato plugin disable trovato_captcha
```

See [Part 5](../tutorial/part-05-forms-and-input.md) of the tutorial.
