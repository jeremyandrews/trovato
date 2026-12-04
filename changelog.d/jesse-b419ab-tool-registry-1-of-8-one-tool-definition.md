The kernel has one tool registry and one invoker. A tool is declared once, in
`crates/kernel/src/tools/`, with its name, title, description, input and output
JSON Schemas (generated from Rust types), effect (`read`, `write` or
`destructive`), required permission, and a `describe` for every tool that
changes something. Nothing but `tools::invoke` runs a handler: it validates the
input against the schema (the new `jsonschema` dependency), loads the caller's
permissions, checks the permission, applies the rate limit and, for an AI
channel, the token budget, runs the handler, checks the output against its
schema in debug builds and tests, writes the audit row and emits a tracing span.
The operations the MCP server offered (the ten content tools and the four
stage tools) are now registered tools, the MCP
server lists and calls them from the registry (with `annotations`,
`outputSchema` and `structuredContent`), and `GET /api/v1/tools`,
`GET /api/v1/tools/{name}` and `POST /api/v1/tools/{name}` serve the same
registry. Every call leaves one row in the new `tool_invocation` table, with
values a schema marks `x-sensitive` replaced by `[redacted]`; writes and
refusals are recorded on every surface and reads for every caller that is not an
interactive browser session. Rows are pruned by cron after
`tools.audit_retention_days` (default 90), and `/admin/reports/tools` lists and
filters them. MCP tool names changed (`list_items` is `item_list`, and so on),
inputs are validated strictly, and results are structured JSON; see
UPGRADING.md. The design is `docs/design/tools.md`.
