# A human check on public forms

A site can ask anonymous visitors to pass a human check (a challenge widget
from a vendor) before the kernel accepts some public forms: registration, the
password reset request and the contact form by default. Signed in visitors are
never asked. The design is in
[docs/design/slots.md](../design/slots.md#the-human-check-slot).

## Choosing the provider

`form.human_check` is a provider slot with exactly one provider.

| Setting | Default | Meaning |
|---|---|---|
| `SLOT_FORM_HUMAN_CHECK` | `builtin` | `builtin` asks nothing and changes no form; `plugin:<machine name>` is a plugin that offers `form.human_check`. A list refuses to start. |
| `HUMAN_CHECK_FORMS` | `comment_form,user_register,user_password_reset_request,trovato_contact_message` | The form ids an anonymous visitor must pass the check on, comma separated. Setting it replaces the default list; a malformed id, or a value of commas only, refuses to start. |

With a plugin, the plugin must be installed, enabled, offer the slot and
implement `tap_slot_form_human_check`, or the server refuses to start. It may
not declare the `db` or `mail` host interfaces. It reads its own settings (a
site key, a secret) through its plugin variables. The plugin that ships with
Trovato is `trovato_captcha`, Cloudflare Turnstile: [CAPTCHA](../plugins/captcha.md)
says how to set it up.

Sign in (`user_login`) is not on the default list: its lockout already limits
guessing, and a check there stands in front of everyone signing in. Add it to
`HUMAN_CHECK_FORMS` to ask it there too. Anonymous visitors cannot comment on
this kernel yet, so `comment_form` on the list guards nothing today.

## What changes on the page

A marked form shows the provider's widget just above its button, and the
provider's script. The page's Content Security Policy gains the provider's
sources in `script-src`, `frame-src` and `connect-src`. They are asked for once,
when the server starts: **a provider whose sources change needs a restart.**

The widget's description is cached for 60 seconds. Saving one of the
provider plugin's variables drops the cache on the server that saved it at
once; the other servers of a cluster see the change within a minute.

## When the provider cannot answer

The check fails closed. A description the kernel refuses, a provider that
traps, times out or answers something unreadable, and a vendor that cannot be
reached all refuse the submission with "The human check could not be
completed. Please try again." A refused description also shows "The human
check is not available right now" in place of the widget, and is logged at
error level. With a provider chosen, no anonymous submission of a marked form
is accepted without the provider's `pass`.

The JSON endpoints that stand for a marked form (`/user/register/json`, the
JSON password reset request and set-password requests, `/user/login/json` when
`user_login` is marked) ask the same check, with the token in the request body
under the field name the provider gives.

## Turning it off

Set `SLOT_FORM_HUMAN_CHECK=builtin` (or remove it) and restart. Every form and
the policy are then exactly as they are without the slot.
