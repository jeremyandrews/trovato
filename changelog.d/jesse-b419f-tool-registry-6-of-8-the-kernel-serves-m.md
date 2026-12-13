A site now serves MCP itself, over Streamable HTTP at `/mcp`, and the separate
`trovato-mcp` binary is gone.

An AI client connects with `claude mcp add --transport http <name>
https://<site>/mcp --header "Authorization: Bearer <token>"` (Cursor, VS Code,
Claude Desktop and STDIO only clients are in `docs/mcp.md`). Every call goes
through the tool invoker as the token's user with the token's grant, on channel
`mcp`, so a write is a proposal whatever the grant. `tools/list` follows the
registry live: the tools the user may call with that token, with titles,
annotations and schemas, and the server sends `notifications/tools/list_changed`
when a plugin is enabled or disabled or the user's roles change. Sessions
(`Mcp-Session-Id`) live in Redis, so any server of a cluster answers any
request. The endpoint refuses a request without a valid token (401 with
`WWW-Authenticate: Bearer`) and one whose `Origin` is not the site's own, and
the site setting `mcp_enabled` turns it off.

**Breaking:** `crates/mcp-server`, the `trovato-mcp` binary and its
`/app/trovato-mcp` in the image are removed; see `UPGRADING.md` for how to
connect instead.
