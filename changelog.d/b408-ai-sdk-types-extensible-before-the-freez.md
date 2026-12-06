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
with a warning rather than a deny or a panic.
