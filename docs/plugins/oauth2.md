# OAuth2 server

The `trovato_oauth2` plugin makes the site an OAuth2 authorization server, so
another application can get signed tokens for the site's API instead of
holding a password. It ships off because it is unfinished: it issues tokens,
but nothing on the site honours them yet (see
[What is missing](#what-is-missing)). Do not turn it on to give an application
access; use an API token instead.

**On by default:** no. The default applies only when a site first discovers the
plugin; turn it on or off at **Plugins** (`/admin/plugins`) or with
`trovato plugin enable trovato_oauth2` / `trovato plugin disable trovato_oauth2`.
While it is off, `/oauth/authorize`, `/oauth/token` and `/oauth/revoke`
answer "Page not found".

## Configuring it

- **`JWT_SECRET`**: the operator sets it in the site's environment and
  restarts. It signs the tokens and must be at least 32 bytes
  (`openssl rand -hex 32` makes one). Without it, or with a shorter one, the
  plugin can be on but OAuth2 stays off: the three addresses answer "OAuth not
  enabled", and the log says why at every start.
- **Clients**: there is no admin screen. The plugin registers **OAuth Clients**
  (`/admin/config/oauth`) in the menu, but no route serves it, so it answers
  "Page not found". Clients come from the site's configuration:
  `trovato config import` reads them and `trovato config export` writes them.
  A client's secret is never written into the file; the file names an
  environment variable that holds it.

What the three addresses do:

- `/oauth/authorize`: the authorization code grant. The visitor must be signed
  in. PKCE with `S256` is accepted, and required for a client with no secret.
- `/oauth/token`: the `authorization_code`, `client_credentials` and
  `refresh_token` grants, each only for a client allowed it. An access token
  lasts an hour, a refresh token 30 days.
- `/oauth/revoke`: revokes a token.

## Permissions

- `administer oauth clients`: meant for the **OAuth Clients** screen. It is the
  permission on that menu entry, which no route serves, so today it allows
  nothing. The plugin also adds an `oauth_admin` role holding it.

## With nothing configured

With the plugin on and no `JWT_SECRET`, OAuth2 is off and the three addresses
answer "OAuth not enabled". With a secret and no clients, every request names
an unknown client and is refused.

## What is missing

- **No consent screen.** `/oauth/authorize` gives the client a code for any
  signed-in visitor at once, without asking them.
- **Scopes are not enforced.** A client can be limited to a list of scopes,
  and a token carries only those, but no part of the site checks a token's
  scope.
- **Tokens grant nothing yet.** The site checks a token's signature and that it
  was not revoked, but no page or API reads who the token belongs to, so a
  request that carries one is served as if nobody were signed in.
