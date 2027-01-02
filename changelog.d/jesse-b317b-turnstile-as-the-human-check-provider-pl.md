With `SLOT_FORM_HUMAN_CHECK=plugin:trovato_captcha`, a site key and a secret, the public forms show the Cloudflare Turnstile widget to anonymous visitors. The page's policy allows `https://challenges.cloudflare.com` for scripts and frames, and nothing more.

**Behavior change:** `trovato_captcha` fails closed. A missing key or a missing token refuses the submission; both used to let it through. The plugin checks nothing until `SLOT_FORM_HUMAN_CHECK` names it. See `UPGRADING.md`.

**Security:** the token sent to Cloudflare is form encoded, so a visitor can no longer add or replace parameters of the check. The visitor's address is sent with it.

`trovato_captcha` has a new setting, the Turnstile site key. The `administer captcha` permission no longer claims to bypass the CAPTCHA.
