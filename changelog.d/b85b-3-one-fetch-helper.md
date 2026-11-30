### Changed

- Every script that talks to the site goes through one helper,
  `Trovato.fetch` in `static/js/trovato.js`. It sends the page's CSRF token,
  takes the next one from the answer, and shows a refusal's own message instead
  of a bare status code. The kernel now hands back the next token in
  `X-CSRF-Token` after every header CSRF check, in one place, where the AI
  assistant, account recovery and `/system/ajax` each did it themselves.
  Every admin page carries a `csrf-token` meta tag.

### Fixed

- A second message in the AI chat widget no longer fails with 403: the first
  answer now carries the token the second needs.
- The gather builder's live preview and save keep a query's `record_type`,
  `routes` and `feed`, which loading it into the builder used to drop (B58).
- Saving a gather in the builder no longer breaks a filter the builder cannot
  edit as text. A contextual value such as `{"url_arg": "author"}` was saved
  as the string `[object Object]`, and an operator the builder does not list
  (`has_tag`) as `equals`, so saving the blog's gather broke its author and
  tag pages. Such a filter is now shown as it is stored, read only, and kept.
