# Changing the site's domain

Moving a site to a new domain touches `SITE_URL`, and `SITE_URL` is where the
kernel takes the WebAuthn relying party ID (RP ID) from. A browser binds every
passkey to the RP ID it was created under, so a move that changes the host
silently makes every registered passkey unusable. This page is the passkey half
of a move. Read it before you change `SITE_URL`.

## 1. Run the check first

```sh
trovato domain check --site-url https://new.example.org
trovato domain check --site-url https://new.example.org \
    --rp-id old.example.org --related-origins https://new.example.org
```

It reads the database and changes nothing. It prints how many passkeys would
stop working under the settings you give it, and lists by username every active
account with no password and no passkey that would still work, who could not
sign in after the move. It exits 1 when that list is not empty, so a deploy
script can stop on it. Run it once per choice below and compare.

## 2. Choose

**Keep the old RP ID and use related origins.** Set
`WEBAUTHN_RP_ID=old.example.org` and
`WEBAUTHN_RELATED_ORIGINS=https://new.example.org` next to the new `SITE_URL`.
Existing passkeys keep working from the new domain: the browser fetches
`https://old.example.org/.well-known/webauthn`, finds the new origin listed, and
allows the ceremony. This needs:

- the **old domain to keep serving** `/.well-known/webauthn` (the kernel
  answers it on any host, so point the old domain at the same site, or serve
  the same JSON there; the redirect rules of the old domain must not redirect
  that path);
- a browser that supports related origin requests: Chrome and Edge 128 and
  later, Safari 18 and later. Firefox does not yet; there the old passkeys do
  not work, and neither does registering a new one while the old RP ID is kept
  (it is the old RP ID that the browser refuses on the new origin). Those users
  sign in another way, and need the other choice below to get a passkey again.

The kernel also accepts a ceremony whose page origin is `https://<old RP ID>`
itself, because the WebAuthn library always allows the RP ID's own origin.

Browsers also cap the number of distinct labels they accept across related
origins, so list only the origins you need. Origins must be `https://`.

**Start a new RP ID.** Change `SITE_URL` and nothing else. New passkeys are
registered under the new host. Old passkeys cannot be used; every user with a
passkey adds a new one. Before the move, make sure each passwordless account
keeps some other way in (the check lists the ones that do not).

## What users see

- A passkey registered under another RP ID than the site's current one is left
  out of the sign in, so it is not offered. Nothing is deleted.
- `/user/passkeys` shows it with "Created on *old domain*. It no longer works
  here; add a new passkey." and a remove button.
- After any successful sign in by an account that has such a passkey, a notice
  once links to `/user/passkeys`.

## Feeds

Feed entry IDs are `urn:uuid:<item id>`, not URLs (`routes/feed.rs`), so they
survive a change of domain: feed readers do not announce every post again.

## Old domain redirect and stored links

Coming in B392.
