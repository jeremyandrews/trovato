A plugin's `Cache-Control` is now a ceiling the kernel only tightens, and a
Lean proof says so.

B489 let plugin routes set `Cache-Control`, but allowlisted header names, not
directive values, so the merge had nothing to tighten: the plugin's value went
out as written unless the request carried the session cookie or
`Authorization`, or the response set a cookie. An anonymous `POST` kept
`public, s-maxage=600`, `public, private` and `public, no-store, s-maxage=600`
went out contradicting themselves, and `s-maxage=6x0, foo=bar` passed through.
When a plugin set the header under two casings of its name, which one won
depended on hash map order. Now the kernel parses the plugin's value against an
allowlist of directives and drops anything else; a session cookie,
`Authorization`, a method other than `GET` or `HEAD`, or a response that sets a
cookie gives exactly `private, no-store`; otherwise `no-store` beats `private`,
which beats `public`, the smaller `max-age` or `s-maxage` wins, and one header
goes out. A comma inside a quoted value no longer splits it, so
`x="a, public"` is one unknown member, and `private="Set-Cookie"` and
`no-cache="Set-Cookie"` read as `private` and `no-cache`. A plugin header a
shared cache may store gains `Vary: Cookie`, and a `Vary` value with bytes past
ASCII keeps its dimensions instead of being replaced by `Cookie`. Kernel
handler responses are otherwise unchanged.

`verification/Trovato/EdgeCache.lean` models the edge cache header decision
and `EdgeCacheTheorems.lean` proves six properties of it: privacy, only
tighten, coherence, preservation for anonymous traffic, malformed input
dropped, and kernel handlers unchanged with `Vary` keeping every dimension.
`trovato_spec --edge-cache` runs the model, and
`edge_cache_lean_differential_test` holds the Rust to it in CI's Lean job
(20,000 cases, a million nightly). `docs/deployment/cdn.md` and
`verification/README.md` list the theorems and their assumptions.
