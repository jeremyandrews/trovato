One write policy and proposals ([#456](https://github.com/jeremyandrews/trovato/pull/456)). The tool invoker now decides, by one rule for every surface, whether a write
runs or becomes a proposal. A read runs. A `write` or `destructive` tool runs at
once only for a person at a browser (a session with its CSRF token) or an API
token holding the `apply` grant on the JSON API, which no token holds yet.
Everyone else, always MCP, the AI Assistant and any in site AI channel, gets a
stored proposal: HTTP 202 on the JSON API and `structuredContent` on MCP, with
`proposal_id`, `summary`, `effect` and `review_url`. A person applies or
rejects it at the new `/admin/proposals` (the permission `apply proposals`, or
their own proposals), where applying runs the tool again through the invoker as
that person, on the stored input, so access is checked when it is applied. A
destructive proposal reads as high risk and needs a confirmation. Proposals
expire after `tools.proposal_expiry_days` (default 7), swept by cron, and every
proposal and every decision is a `tool_invocation` row. The new read tool
`proposal_get` lets an agent see whether a person applied its proposal, and
only its own. The AI Assistant's proposals moved onto the same `tool_proposal`
table and the same apply path; the old `ai_proposal` rows were copied across.
See `UPGRADING.md`.
