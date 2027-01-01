Adding a passkey, setting up an authenticator app, making account recovery codes and
linking an external provider ask for a proof that the account is its owner's, in the
same request. Before, `POST /user/webauthn/register/start` needed only a session and its
CSRF token, so somebody at an unlocked laptop could add a passkey of their own and sign
in with it from then on, with no code, since a passkey is a second factor. The two factor
setup asked for the password only of an account that had one, so on an account without a
password an open session could set up an app and then use its code to add a passkey.
Recovery codes and a linked provider, both made from an open session alone, led to the
same place through a password reset or a fresh sign in. The root cause was that adding a
way into an account was treated as an ordinary change to it, which a session may make,
rather than one that asks again who is there.

The rule is in one place, `services::account_proof`: an account with an app gives a code
or a recovery code; one whose role requires its passkey gives a passkey; one with a
password gives it or a passkey; one with only a passkey gives a passkey; one with none of
these gives a sign in made in that session less than ten minutes ago. A passkey proves
through its own ceremony, `POST /user/webauthn/proof/start`. A wrong password or code
counts in the account's limit and its sign in lock, and each refusal is recorded as
`account.proof_refused`. `/register/finish` asks again under the account's lock and
refuses a passkey whose proof would not be accepted now, or whose proving passkey or app
is gone. Removing the password or a passkey ends the session's recent sign in, so it
cannot be left as the proof that remains. `/user/passkeys` shows the field it needs
before the button is pressed. The linked account forms are now account forms
(`user_external_link`, `user_external_unlink`), which plugins cannot alter.

API clients that register a passkey or make recovery codes send the proof in the JSON
body; a request without one is refused with `403` `proof_required` and the `proofs` the
account may give.
