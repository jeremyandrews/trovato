After a domain move the old domain now answers a permanent redirect to the
same path on the new one, and links to it stored in content can be rewritten.
`SITE_URL_ALIASES` lists the old host names (startup refuses one equal to the
`SITE_URL` host); `/health`, `/.well-known/acme-challenge/*` and
`/.well-known/webauthn` are still answered on them. `trovato domain
rewrite-links --from <old origin> --to <new origin>` is a dry run until
`--apply`, rewrites item fields (as a new revision), comment bodies, menu
links, tile configuration, redirect destinations and site settings in one
transaction, and `trovato domain check` reports the alias and the counts.
`docs/operations/changing-domain.md` is now the full runbook, mail included.
