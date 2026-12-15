# Connecting an AI client over MCP

A Trovato site serves the Model Context Protocol itself, over Streamable HTTP
at `https://<site>/mcp`. There is nothing to install and no database or Redis
credential to hand a client: the client holds an API token and the site does
the rest.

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

The custom connector form takes only a URL and has no field for an API token,
so it cannot reach `/mcp` until OAuth is supported. Use the `mcp-remote` bridge
in `claude_desktop_config.json`, which sends the token (Claude Desktop starts
STDIO servers):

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
  revoked or whose user is blocked: `401` with `WWW-Authenticate: Bearer`. The
  token is checked again on every request, so a revoked token fails the next
  call, even inside an open session.
- An `Origin` header naming a host that is not the site's (`SITE_URL`'s host or
  a hosted site's address): `403`. Clients that are not browsers send no
  `Origin` and pass.
- `404` when the site setting `mcp_enabled` is `false` (it is on when unset),
  or the AI switch has `external_agents` off, which answers with the switch's
  message.

Turn the endpoint off and on with the `mcp_enabled` row of the `site_config`
table (a JSON boolean; the change takes effect on every server at once):

```sql
INSERT INTO site_config (key, value) VALUES ('mcp_enabled', 'false')
ON CONFLICT (tenant_id, key) DO UPDATE SET value = EXCLUDED.value;
```

OAuth sign in for clients that cannot hold a token is not part of this release.

## Limits

`notifications/tools/list_changed` is sent by the instance that served the
session's `initialized` notification. A session later served by another
instance still lists and calls correctly, but a client there learns of a
changed tool list by calling `tools/list` again, which it does on reconnect.
Host header validation is left to the site's tenant resolution; `Origin` is
checked strictly.
