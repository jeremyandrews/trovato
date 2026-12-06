The AI types in `trovato-sdk` can now grow after 1.0 without breaking a plugin.
`AiOperationType`, `AiMessage`, `AiRequestOptions`, `AiRequest`, `AiUsage`,
`AiRequestContext` and `AiRequestDecision` are `#[non_exhaustive]`, as
`AiResponse` already was, so a field or variant added in a 1.x minor release is
not a breaking change. A plugin builds them through constructors and setters
(`AiRequest::chat`, `AiRequest::embedding`, `AiRequest::new` with `with_provider`,
`with_model`, `with_messages`, `with_input` and `with_options`;
`AiRequestOptions::new` with a setter per field; `AiMessage::new`;
`AiUsage::new`; `AiRequestContext::new` with `with_item` and `with_field`) and
matches the enums with a wildcard arm. The JSON each type sends is byte for byte
what it was, so plugins built against the previous SDK keep working unchanged.

`AiRequestDecision::AllowModified` is documented as reserved: until
`tap_ai_request` dispatches with a modified request the kernel treats it exactly
as `Allow`, and a later release adds a separate variant carrying the modified
request. The kernel's aggregation of `tap_ai_request` answers, ready for when
dispatch lands, lets a deny win, counts `AllowModified` as allow, and counts a
decision it does not know, from a plugin built against a newer SDK, as allow
with a warning rather than a deny or a panic. An `ai_request()` for an
operation the kernel does not serve, including one a newer SDK names, is now
refused with `ERR_AI_OPERATION_UNSUPPORTED` before any provider is looked for;
it used to come back as `ERR_AI_NO_PROVIDER` when no provider was configured for
that operation, or `ERR_AI_INVALID_REQUEST` for an operation name the kernel
did not know.

The access verdicts `AccessResult` and `FieldAccessResult` are
`#[non_exhaustive]` too, with their variants and JSON unchanged: a plugin returns
them as before and matches them with a wildcard arm. The kernel fails closed on a
verdict it does not map, the opposite of the AI rule on purpose: an unknown
`AccessResult` from `tap_item_access` or `tap_comment_access` counts as Deny, and
an unknown `FieldAccessResult` hides the field, while the other votes in that
plugin's answer still count. A kernel test names every current
variant of both enums and checks it against the SDK's declaration, so a variant
added later fails a test until it is mapped on purpose.
