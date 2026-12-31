## Registering a passkey and making recovery codes ask for a proof

**Who this affects:** an API client or script of your own that calls
`POST /user/webauthn/register/start` or `POST /user/recovery-codes/generate`. The pages
of the site need nothing.

**What changed:** both refuse a request that carries no proof that the account is its
owner's, with `403` and `"code": "proof_required"`. Send `current_password`, `code` or
`passkey` in the JSON body, as the `proofs` of that answer say
([API reference](docs/api-reference.md)). A passkey registration started on a server
of the previous release and finished on this one is refused: start it again.
