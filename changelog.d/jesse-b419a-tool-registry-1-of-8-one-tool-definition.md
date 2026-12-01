The ten operations the MCP server exposed by hand (list, get, create, update
and delete items; search; list content types, categories and tags; run a
Gather query) are now one named tool each, declared once in a new kernel
registry (`crates/kernel/src/tools/`) with a schema generated from its Rust
types, an effect (read, write or destructive) and the permission it takes. A
new invoker is the only code that runs a tool's handler: it validates input
against the full JSON Schema, checks the permission, applies the site's rate
limit and AI token budget, runs the handler, and writes one row to a new
`tool_invocation` table — on every surface, not only when the audit log
plugin is enabled. The MCP server's `tools/list` and `tools/call`, and a new
generic `GET /api/v1/tools`, `GET /api/v1/tools/{name}` and
`POST /api/v1/tools/{name}`, both read the same registry, so the two surfaces
can no longer drift apart. `/admin/reports/tools` lists and filters the audit
trail, pruned by a new cron task against a configurable retention window
(default 90 days).

Every MCP tool was renamed to the registry's `<owner>_<action>` convention
(`list_items` is now `item_list`, and so on) and its published schema changed
shape; see `UPGRADING.md`.
