# OAuth2 server

The `trovato_oauth2` plugin makes the site its own OAuth 2.1 authorization
server, so an MCP client such as claude.ai, ChatGPT or Claude Code can connect
with nothing but the site's address: the person signs in, chooses what the app
may do, and the app gets a token for that person. [MCP](../mcp.md) says how to
connect each client and how the authorization works; this page says what the
plugin turns on.

**On by default:** no. The default applies only when a site first discovers the
plugin; turn it on or off at **Plugins** (`/admin/plugins`) or with
`trovato plugin enable trovato_oauth2` / `trovato plugin disable trovato_oauth2`.
While it is off, every address below answers "Page not found", and an MCP
client must hold an API token instead.

## Configuring it

- **`JWT_SECRET`**: the operator sets it in the site's environment and
  restarts. It signs the tokens and must be at least 32 bytes
  (`openssl rand -hex 32` makes one). Without it, or with a shorter one, the
  plugin can be on but OAuth stays off, and the log says why at every start.
- **`SITE_URL`**: set it to the exact `https` address people use. Tokens and
  the metadata documents name it, so changing it makes every client connect
  again.
- **OAuth Clients** (`/admin/config/oauth`): every app that introduced itself,
  the clients an administrator configured, a **Revoke** for each, and "Let
  apps register themselves", which is ticked unless somebody cleared it.
  Clear it to keep new apps out; those already known stay.
- **Configured clients** come from the site's configuration:
  `trovato config import` reads them and `trovato config export` writes them.
  A client's secret is never written into the file; the file names an
  environment variable that holds it.

What the plugin serves:

- `/.well-known/oauth-protected-resource` and
  `/.well-known/oauth-authorization-server`: the metadata a client reads to
  find everything else.
- `/oauth/register`: an app registers itself, up to 20 times an hour from one
  address.
- `/oauth/authorize`: the person signs in and sees a consent page naming the
  app, the host the answer is sent to and whether the app registered itself,
  and chooses what it may do (`content:read`, `content:write` or `full`). PKCE
  with `S256` is required of every client.
- `/oauth/token`: the `authorization_code` and `refresh_token` grants. There is
  no `client_credentials` grant: a token always stands for a person who
  consented. A program that acts for nobody uses an API token of an account
  made for it (`/user/tokens`). An access token lasts an hour; a refresh token
  lasts 30 days from its last use and works once.
- `/oauth/revoke`: a client gives a token up.
- `/user/connected-apps`: each person's list of the apps they let in, with a
  **Disconnect** for each.

A token works only at `/mcp`, for reading under `/api/`, and at
`POST /api/v1/tools/{name}`, where a write becomes a proposal a person applies.
It never exceeds its account's own permissions.

## Permissions

- `administer oauth clients`: the **OAuth Clients** screen, its revoke buttons
  and the registration switch. The plugin also adds an `oauth_admin` role
  holding it.

Anyone signed in can consent for their own account and use
`/user/connected-apps`.

## With nothing configured

With the plugin on and no `JWT_SECRET`, OAuth is off: the addresses answer
"OAuth not enabled", and an MCP client must hold a token. With a secret set, an
app can register itself at once, but it can do nothing until a person signs in
and allows it.
