## Turnstile is the human check provider, and refuses when it cannot check

**Who this affects:** a site that set a Cloudflare Turnstile secret key for
`trovato_captcha`, with a widget drawn by its own theme or plugin. Every other
site sees no change.

**What changed:** the plugin no longer checks tokens when a form is validated. It
fills the `form.human_check` slot instead: the kernel draws the widget on the
public forms, and an anonymous submission is refused unless Cloudflare passes it.
Before, a submission with no token, or a site with no key, went through. Until
you choose the plugin for the slot, nothing checks Turnstile tokens at all.

**What to do:** after upgrading, save the site key beside the secret at
`/admin/plugins/trovato_captcha/settings`, take the widget out of your theme, then
set `SLOT_FORM_HUMAN_CHECK=plugin:trovato_captcha` in the server's environment and
restart. [docs/plugins/captcha.md](docs/plugins/captcha.md) has the steps, and
which forms are covered.
