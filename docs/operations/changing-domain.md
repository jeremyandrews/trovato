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
  sign in another way, and need the other choice below to get a passkey again. When a
  role requires a second factor of them and the passkey is the only one, the password is
  refused, so they need another browser, or `trovato user reset-second-factor <user>
  --passkeys`: have them add an app before the move.

A passkey sign in asks for no code, also when the account has two-factor
authentication. Somebody whose passkey stops working signs in with the password and
is then asked for the code from their app, so tell them before the move to have the
app or their recovery codes at hand.

The kernel also accepts a ceremony whose page origin is `https://<old RP ID>`
itself, because the WebAuthn library always allows the RP ID's own origin.

Browsers also cap the number of distinct labels they accept across related
origins, so list only the origins you need. Origins must be `https://`.

**Start a new RP ID.** Change `SITE_URL` and nothing else. New passkeys are
registered under the new host. Old passkeys cannot be used; every user with a
passkey adds a new one. Before the move, make sure each passwordless account
keeps some other way in (the check lists the ones that do not).

When a role requires a second factor of somebody whose passkey was the only one, the
password then signs in to the pages that set up a new one, and to nothing else. Whoever
knows the password can do that, so have them add an app before the move.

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

The kernel builds every absolute URL from `SITE_URL`, never from the request's
`Host`, and answers on any host. Without more, the old domain keeps serving a
full copy of the site after a move: search ranking splits, and users stay on
the old address. `SITE_URL_ALIASES` fixes that; `trovato domain rewrite-links`
fixes the links editors pasted into content. The runbook below is the whole
move, in order.

### Runbook

1. **Check.** `trovato domain check --site-url https://new.example.org` (and the
   passkey variants above). It also prints whether the old host is in
   `SITE_URL_ALIASES` and a dry run of the stored link counts.
2. **DNS and certificate.** Point the new host at the site and get a certificate
   for it. Keep the old host's DNS and certificate: a browser must be able to
   reach the old host over TLS to receive the redirect. If you renew with HTTP-01,
   `/.well-known/acme-challenge/*` is answered on the old host, not redirected.
3. **Settings.**
   - `SITE_URL=https://new.example.org`
   - `SITE_URL_ALIASES=old.example.org` (comma separated host names, no scheme;
     a `www.` form is a separate host)
   - the passkey settings you chose above (`WEBAUTHN_RP_ID`,
     `WEBAUTHN_RELATED_ORIGINS`).
4. **Mail.** The sender address is two settings, and a move needs both:
   - `SMTP_FROM_EMAIL` in the environment, and
   - `site_mail` at `/admin/config/site` (the address the site names as its own).

   Before you switch, publish SPF, DKIM and DMARC records for the new mail
   domain, and have your SMTP provider verify it. Mail from an address on a
   domain with no records lands in spam or is refused.
5. **Restart.** Startup refuses a `SITE_URL_ALIASES` entry that is the host of
   `SITE_URL` (it would redirect forever), naming the variable.
6. **Stored links.** Dry run first, then apply:

   ```sh
   trovato domain rewrite-links --from https://old.example.org --to https://new.example.org
   trovato domain rewrite-links --from https://old.example.org --to https://new.example.org --apply
   ```

7. **Sitemap.** Submit the new site's sitemap (`https://new.example.org/sitemap.xml`)
   in the search engines' consoles, and use their change of address tools if
   they offer one for the old property.
8. **Retire the alias.** Keep `SITE_URL_ALIASES` and the old host's DNS and
   certificate for **at least a year**: search engines and other sites keep
   linking to the old address for that long. To retire it, remove the entry,
   restart, and let the old host's DNS go (or point it elsewhere). From then on
   the old host serves whatever its DNS says, not this site.

### What the redirect does

A request whose `Host` (port stripped, any letter case) is an alias gets a
`301` to the same path and query on `SITE_URL`'s origin, before the site
resolves which site it is for, so it holds on every host mode. Answered normally
on the alias, because a load balancer or a browser asks them by any host:

- `/health`, `/health/live` and `/health/ready`;
- `/.well-known/acme-challenge/*`;
- `/.well-known/webauthn` (the related origins document above).

With no aliases the behaviour is exactly what it was. A host that is neither
`SITE_URL`'s, an alias nor a hosted site's domain is served as before: the
kernel does not start refusing unknown hosts, so development and IP access keep
working. An alias belongs to the install, not to one hosted site; a hosted
site's own domains are managed with `trovato site domain`, and its previous
domain is not redirected by this setting (see Known limits).

### What `rewrite-links` covers

It matches `http://` and `https://` followed by the old host (any letter case),
where the host ends: `https://old.example.org` does not match
`https://old.example.org.evil.test`, `https://old.example.org-shop.test` or
`https://old.example.org:8443` (give `--from https://old.example.org:8443` to
move that origin). Dry run is the default: it prints, per table and column, how
many rows hold the old origin and up to 10 examples, and changes nothing.
The old host's default port (`:443` or `:80`) is rewritten with it. A link whose
host is really something else (`https://old.example.org@other.test/`) or that
sits inside another scheme (`custom-https://old.example.org/`) is left alone.
A move of the scheme alone (`http://old.example.org` to
`https://old.example.org`) rewrites only the old scheme, so a second run finds
nothing. The text is rewritten as stored, so a JSON object key that is itself a
link to the old origin is renamed too; two menu links in one menu that differ
only by `http://` or `https://` become equal, and the menu then shows both:
remove one. Examples show stored text (control
characters blanked), so read a dry run's output with care when links carry
tokens.
`--apply` rewrites in one transaction (all or nothing), then drops the running
servers' caches of items, menus, gathers, redirects and site settings, and the
stored pages.

| Stored text | Rewritten as |
| --- | --- |
| `item.fields`, every field value of an item, tiles among them | a new revision, log message `Domain move: <old> to <new>`; the item's current fields change with it. A translation that was up to date with its item gets one too when the item's text changed, so that its translator is told of no change |
| `comment.body` | in place |
| `menu_link.path`, the address of a menu link | a new revision of the link, which is an item |
| `site_config.value` | in place |
| `redirect.destination`, where the redirects plugin's table exists | in place |

Left out: older item revisions (history stays as written) and staged revisions
not yet published (they still hold the old links; republish after editing them),
`redirect.source` (a path, not a link), protocol relative links
(`//old.example.org/x`), plugin owned tables other than `redirect`, and links
in files or in the search index (`trovato search rebuild` refreshes the index).
The command runs over every site of the install. Run `--apply` once; a second
run finds nothing and changes nothing.

### Known limits

- A hosted site that changes its primary domain does not get a redirect from
  the previous one: the `tenant_domain` table maps a domain to a site and has
  no "moved from" state. Keep the previous domain added to the site, or
  redirect it at your proxy.
