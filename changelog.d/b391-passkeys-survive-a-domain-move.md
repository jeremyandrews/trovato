Passkeys survive a domain move. A passkey now records the WebAuthn RP ID it
was registered under (`webauthn_credentials.rp_id`). `WEBAUTHN_RP_ID` keeps an
old RP ID after `SITE_URL` changes and `WEBAUTHN_RELATED_ORIGINS` lets the new
origin use it, served at `GET /.well-known/webauthn` (404 when unset).
Passkeys of another RP ID are left out of sign in, shown on `/user/passkeys`
as belonging to the old domain, and never deleted. `trovato domain check
--site-url <url>` says before a move which accounts would be locked out. See
`docs/operations/changing-domain.md`.
