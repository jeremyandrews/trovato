Server search matches a typed word as a prefix again: "kernel" finds
"kerneltrap" and "kernels", the way it did before B160, on a migrated site
whose visitors learned that from Drupal.

B160 moved the server search from a hand-built `to_tsquery` string (each word
with `:*` appended, pasted straight into tsquery syntax) to
`websearch_to_tsquery`, because punctuation in a typed query was tsquery
syntax and a search for "noank & mystic" answered 500. That fixed the crash,
but `websearch_to_tsquery` has no prefix operator, so the prefix match was
lost as a side effect, never as a decision.

The query is parsed by hand again, the same shape `websearch_to_tsquery`
read (bare words, "quoted phrases", `or`, a leading `-`), but every lexeme is
quoted as a tsquery literal before it reaches `to_tsquery`, so no character
the visitor types is ever read as tsquery syntax, and `:*` is appended to a
bare word only. A quoted phrase still matches only as that exact phrase, with
no prefix matching inside the quotes.
