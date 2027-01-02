# CAPTCHA (Cloudflare Turnstile)

The `trovato_captcha` plugin puts Cloudflare Turnstile on a site's public forms
and refuses an anonymous submission that Cloudflare does not say is human. It
fills the kernel's `form.human_check` slot, described for operators in
[A human check on public forms](../deployment/human-check-slot.md).

**On by default:** yes, and it does nothing until an operator chooses it. The
default applies only when a site first discovers the plugin; turn it on or off
at **Plugins** (`/admin/plugins`) or with `trovato plugin enable trovato_captcha` /
`trovato plugin disable trovato_captcha`.

## Configuring it

1. In the Cloudflare dashboard, under Turnstile, add a widget for the site's
   host name. Leave its pre-clearance cookie off. It gives a site key and a
   secret key.
2. As an administrator, open **Plugins, CAPTCHA, Settings**
   (`/admin/plugins/trovato_captcha/settings`) and save both:
   - **Turnstile site key**: public; the widget on the page carries it.
   - **Turnstile secret key**: stored as a secret. The screen never shows it
     back, and config export leaves it out.
3. Choose the plugin in the server's environment and restart the server:

   ```sh
   SLOT_FORM_HUMAN_CHECK=plugin:trovato_captcha
   ```

Save the site key before the restart. The kernel adds Cloudflare's origin to
the page's Content Security Policy when the server starts, and only when the
site key is set by then. If you set the first site key later, restart once
more: until then the browser blocks the widget and the forms refuse. A later
change of either key needs no restart.

On a network of sites, each site may have keys of its own; a site without them
uses the network's. Set the network's site key as well, because the policy is
made from it at startup.

The server reaches Cloudflare at `https://challenges.cloudflare.com`, a public
address, so no `PLUGIN_HTTP_PRIVATE_ALLOW` entry is needed.

## Which forms

Registration (`user_register`), the password reset request
(`user_password_reset_request`) and the contact form
(`trovato_contact_message`), for anonymous visitors. Signed in visitors are
never asked, whatever their permissions. The list also names `comment_form`,
which anonymous visitors do not have on this kernel. `HUMAN_CHECK_FORMS`
replaces the list; sign in is left out of it by default.

## What a visitor gets

Each of those forms shows the widget above its button, and loads Cloudflare's
script. `https://challenges.cloudflare.com` joins the policy in `script-src`
and `frame-src`, and nothing else does.

When the form is sent, the plugin asks Cloudflare about the token the widget
posted, and sends the visitor's address with it. Only Cloudflare's success lets
the submission through. Everything else refuses it beside the widget:

| What happened | What the visitor reads |
|---|---|
| No token | "Complete the human check before sending the form." |
| Cloudflare refuses the token | "CAPTCHA verification failed. Please try again." |
| The secret key is missing or wrong, or Cloudflare cannot be reached or gives no readable answer | "The human check could not be completed. Please try again." |
| The site key is missing | "The human check is not available right now, so this form cannot be sent." in place of the widget |

The reason is in the server's log.

The visitor's browser contacts Cloudflare on every page that shows the widget,
so the site's privacy notice should name Cloudflare.

## Testing it

Cloudflare publishes
[keys for testing](https://developers.cloudflare.com/turnstile/troubleshooting/testing/)
that work on any host name, `localhost` included:

| Key | Value | What it does |
|---|---|---|
| Site key | `1x00000000000000000000AA` | The widget always passes |
| Secret key | `1x0000000000000000000000000000000AA` | Every token is accepted |
| Secret key | `2x0000000000000000000000000000000AA` | Every token is refused |

With the site key and the first secret, a form goes through. Change the secret
to the second and the same form is refused. Put the real keys back afterwards:
with the test keys a site accepts everyone or no one.

## Permissions

- `administer captcha`: "Configure CAPTCHA settings". Declared, and checked by
  nothing yet: the settings screen is open to administrators only.

## Turning it off

Set `SLOT_FORM_HUMAN_CHECK=builtin`, or remove it, and restart. While the
plugin is chosen it cannot be disabled, and the server refuses to start if it
is not enabled.

See [Part 5](../tutorial/part-05-forms-and-input.md) of the tutorial.
