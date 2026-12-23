# Connecting an AI client over MCP

A Trovato site serves the Model Context Protocol itself, over Streamable HTTP
at `https://<site>/mcp`. There is nothing to install and no database or Redis
credential to hand a client. A client is let in one of two ways:

- **You give it the address and it asks you.** The client finds out from the
  site how to be authorized, sends you to the site to sign in, and you choose
  what it may do. This is OAuth 2.1, and it is what claude.ai, ChatGPT and any
  client with a "connect by URL" field use. See "Connect with only the address".
- **You make a token and paste it in.** For a script, or a client that takes a
  header. See "Get a token".

- Every tool call goes through the tool invoker as the token's user, with the
  token's grant (scope and tool allowlist), and leaves a `tool_invocation` row
  on channel `mcp`.
- A write over MCP is a proposal whatever the grant: a person applies it at
  the review page (`docs/design/tools.md`).
- `tools/list` shows the tools that user may call with that token, with
  `title`, `annotations` (`readOnlyHint`, `destructiveHint`, `idempotentHint`,
  `openWorldHint: false`), `inputSchema` and `outputSchema`; results carry
  `structuredContent`. The server sends `notifications/tools/list_changed` when
  a plugin is enabled or disabled or the user's roles change.
- Resources: `trovato://site-config`, `trovato://content-types`,
  `trovato://content-type/{name}` and `trovato://recent-items`, for a user who
  holds `access content`.

Protocol: the newest revision rmcp 3.10 implements, `2026-07-28`, which has no
sessions and is served statelessly. A client that negotiates an older revision
(down to `2024-11-05`) gets an `Mcp-Session-Id` session, kept in Redis so any
server of a cluster can answer any request of it.

## Connect with only the address

What the site needs, once:

- `trovato_oauth2` enabled. A new install leaves it off: turn it on at
  **Plugins** (`/admin/plugins`) or with `trovato plugin enable trovato_oauth2`.
  While it is off the addresses below answer "Page not found" and a client
  must hold a token.
- `JWT_SECRET` set to 32 bytes or more (`openssl rand -hex 32`). Without the
  secret the site offers no OAuth and a client must hold a token.
- An `https` address the client can reach, and `SITE_URL` set to exactly that
  address. claude.ai and ChatGPT connect from their own servers, so a site on
  your laptop or behind a VPN cannot be reached.
- "Let apps register themselves" ticked at `/admin/config/oauth`, which it is
  unless somebody cleared it.

### claude.ai and Claude Desktop

On a Free, Pro or Max plan:

1. In Claude, open **Connectors**, choose **Add**, then **Add custom
   connector**.
2. Paste `https://<site>/mcp`, choose **Continue**, then **Add**. Leave the
   OAuth client id and secret empty.
3. Choose **Connect**. The site opens: sign in, look at who is asking, choose
   what it may do, and press **Allow**.

On a Team or Enterprise plan an owner adds the connector under
**Organization settings**, **Connectors**, **Add**, **Web**; each member then
connects it from their own Connectors list and signs in as themselves.

Claude's own page is
[Add a custom connector](https://claude.com/docs/connectors/custom/add-unlisted.md).
The same connector serves Claude Desktop and the mobile apps.

### ChatGPT

Create a connector (OpenAI calls it an app) in ChatGPT's settings with
`https://<site>/mcp` as its server address and OAuth as its authentication,
and leave the client id empty. ChatGPT sends you to the site to sign in and
choose, as above. OpenAI moves these settings between releases and plans;
[its authentication page](https://developers.openai.com/apps-sdk/build/auth.md)
says what it asks of a server, which this site provides.

### Claude Code and VS Code

Add the address with no header; the client opens a browser to sign in.

```sh
claude mcp add --transport http mysite https://example.com/mcp
```

Then `/mcp` inside Claude Code signs in. In VS Code, use the example below
without its `headers` and `inputs`.

### What you are asked

The site shows the name the app gives itself, the host your answer is sent to,
whether the app registered itself, and what it may do:

| Choice | The app may |
| --- | --- |
| `content:read` | see and search the content you can see. Chosen unless you change it, whatever the app asked for |
| `content:write` | also propose new content, edits and deletions |
| `full` | use every tool your account can, administration included. Asks for a second tick |

Whatever you choose, the app never exceeds your account's own permissions, and
a change it makes over MCP is a proposal a person applies.

**Look at the host.** Any app can call itself Claude. The answer goes to the
host shown, so that is what to check: `claude.ai` for Claude, `chatgpt.com` for
ChatGPT. Allow only what you started yourself, just now.

### Afterwards

- **You**: `/user/connected-apps` lists what you let in, with what each may do.
  **Disconnect** ends it at once.
- **An administrator** with "administer oauth clients":
  `/admin/config/oauth` lists every app that introduced itself, the most
  recently used first, and finds one by name, client id or address. **Revoke** ends
  every connection it has and it can never ask again under that id. Clear "Let
  apps register themselves" to keep new apps out; those already known stay.

## How the authorization works

For an operator or a client author. The site is both the protected resource and
its own authorization server.

| Address | What it is |
| --- | --- |
| `/.well-known/oauth-protected-resource` (also with `/mcp` after it) | the resource and who authorizes for it (RFC 9728) |
| `/.well-known/oauth-authorization-server` | the endpoints and what they support (RFC 8414) |
| `/oauth/register` | dynamic client registration (RFC 7591), 20 an hour per address |
| `/oauth/authorize` | where the person signs in and decides |
| `/oauth/token` | a code, or a refresh token, for tokens |
| `/oauth/revoke` | a client gives a token up (RFC 7009) |

A request to `/mcp` without a valid token is answered `401` with a
`WWW-Authenticate: Bearer` header whose `resource_metadata` is the first address
above. Everything else follows from there.

- **Clients.** A client registers itself at `/oauth/register`, or its client id
  is the `https` address of a document that describes it (a Client ID Metadata
  Document), which the site fetches, up to 20 times an hour for each person.
  Both are public clients: they hold no
  secret, so nothing they say about themselves is proven, and the pages say so.
- **Redirect addresses** are `https`, or `http` on `localhost`, `127.0.0.1` or
  `[::1]`, and must be the registered address exactly. Only the port of a
  loopback address may differ, because a program on your computer takes
  whichever is free (RFC 8252). A scheme of an app's own, such as Cursor's
  `cursor://`, is refused; use a token there.
- **PKCE with `S256`** is required of every client, and a code is good for one
  minute and one use.
- **Tokens are for one site.** An access token names the site's `/mcp` as its
  audience and is refused anywhere else, and a request for another resource is
  refused (RFC 8707). The site never passes a token on.
- **Access tokens last an hour.** A refresh token lasts 30 days from its last
  use and is replaced each time. Using a replaced one, or a used code, ends that
  sign in altogether, since two parties then hold it.
- **Every request is checked again**: the sign in, the consent, the app and the
  account. Disconnecting, revoking or blocking takes effect on the next call.
- **Where a token works**: `/mcp`; reading under `/api/`; and
  `POST /api/v1/tools/{name}`. Nowhere else, whatever its scope: no page, no
  other write, no API token of its own, and no consent. It has the same rights
  in all three as an API token with that scope, and never writes directly.
- **Remembered consent.** An app that comes back asking for no more than before
  is let in without the screen, with what you chose before. Asking for more
  shows it again, and so does every sign in by a program on your own computer,
  which cannot be told from another.
- **The record.** Each tool call's `tool_invocation` row carries the client id.
  Giving a consent, ending one and catching a reused token are in the security
  audit log.

## Get a token

Sign in, open `/user/tokens` and create a token for the account the client
should act as. Choose the narrowest scope (`content:read` to look, `content:write`
to propose content changes, `full` for everything the user may do) and, if the
client needs only a few tools, a tool allowlist. Never use an administrator's
account. The token is shown once.

## Claude Code

```sh
claude mcp add --transport http mysite https://example.com/mcp \
  --header "Authorization: Bearer <token>"
```

## Claude Desktop

Connect with only the address, as above. For a site Claude's servers cannot
reach, use the `mcp-remote` bridge in `claude_desktop_config.json`, which sends
a token (Claude Desktop starts STDIO servers):

```json
{
  "mcpServers": {
    "mysite": {
      "command": "npx",
      "args": ["-y", "mcp-remote", "https://example.com/mcp",
               "--header", "Authorization: Bearer ${TROVATO_TOKEN}"],
      "env": { "TROVATO_TOKEN": "<token>" }
    }
  }
}
```

## Cursor

Cursor receives its answer at a `cursor://` address, which this site does not
send codes to. Give it a token.

`.cursor/mcp.json`:

```json
{
  "mcpServers": {
    "mysite": {
      "url": "https://example.com/mcp",
      "headers": { "Authorization": "Bearer <token>" }
    }
  }
}
```

## VS Code

`.vscode/mcp.json`:

```json
{
  "servers": {
    "mysite": {
      "type": "http",
      "url": "https://example.com/mcp",
      "headers": { "Authorization": "Bearer ${input:trovato-token}" }
    }
  },
  "inputs": [
    { "id": "trovato-token", "type": "promptString", "description": "Trovato API token", "password": true }
  ]
}
```

## A client that speaks only STDIO

Run a generic HTTP bridge next to the client, such as `mcp-remote`:

```sh
npx -y mcp-remote https://example.com/mcp --header "Authorization: Bearer $TROVATO_TOKEN"
```

The client starts that command as its STDIO server.

## What the endpoint refuses

- No `Authorization: Bearer` header, or a token that is unknown, expired,
  revoked, meant for another site or whose user is blocked: `401` with
  `WWW-Authenticate: Bearer`, which where OAuth is on says where to be
  authorized. The token is checked again on every request, so a revoked token fails the next
  call, even inside an open session.
- An `Origin` header naming a host that is not the site's (`SITE_URL`'s host or
  a hosted site's address): `403`. Clients that are not browsers send no
  `Origin` and pass.
- `404` when the site setting `mcp_enabled` is `false` (it is on when unset),
  or the AI switch has `external_agents` off, which answers with the switch's
  message.

To turn the endpoint off, save this as `variable.mcp_enabled.yml` in an
empty directory and run `trovato config import <dir>` on that directory.
To turn it back on, change `false` to `true` and import again.

```yaml
key: mcp_enabled
value: false
```

## Limits

`notifications/tools/list_changed` is sent by the instance that served the
session's `initialized` notification. A session later served by another
instance still lists and calls correctly, but a client there learns of a
changed tool list by calling `tools/list` again, which it does on reconnect.
Host header validation is left to the site's tenant resolution; `Origin` is
checked strictly.
