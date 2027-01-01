## Registering a passkey and making recovery codes ask for a proof

**Who this affects:** an API client or script of your own that calls
`POST /user/webauthn/register/start` or `POST /user/recovery-codes/generate`. The pages
of the site need nothing.

**What changed:** both refuse a request that carries no proof that the account is its
owner's, with `403` and `"code": "proof_required"`. Send `current_password`, `code` or
`passkey` in the JSON body, as the `proofs` of that answer say
([API reference](docs/api-reference.md)). An account whose only proof is a recent sign
in (no password, no app, no passkey that works here) sends an empty body within ten
minutes of signing in, and is accepted. A passkey registration started on a server of
the previous release and finished on this one is refused: start it again.

**Plugins:** the forms of `/user/linked-accounts` are now `user_external_link` and
`user_external_unlink`, account forms, so a plugin's `tap_form_alter` of them is
discarded and its form taps no longer hear their typed values. A plugin that altered
`external_link` or `external_unlink` no longer can.
