Plugin routes can read the request headers they declare, set a fixed list of
response headers, and redirect.

An `api` route names the request headers it needs with
`MenuRoute::request_headers` and receives exactly those in
`ApiRequest::headers`; `cookie`, `authorization` and `proxy-authorization`
never reach a plugin. A response may set `cache-control`,
`content-disposition`, `content-language`, `etag`, `expires`,
`last-modified`, `link`, `retry-after`, `vary` and `x-robots-tag` through
`ApiResponse::with_header`, and anything else is ignored. A plugin's
`cache-control` gives way to `private, no-store` on a response a visitor's
session or credentials went into. `ApiResponse::redirect` and
`redirect_with_status` send the visitor to a path on the site or an
`https://` URL (`http://` too when the site's own URL is `http://`), keeping the response's status messages for the next page; any
other location is served as 500. Before, a plugin could not read a provider's
signature header, name a download's file or redirect after a POST, and the
`ApiResponse` docs promised headers it had no field for.

`ApiResponse` is now past clippy's `result_large_err` threshold, so a plugin
returning `Result<_, ApiResponse>` under `-D warnings` allows that lint or
boxes the error, as `trovato_book` and `trovato_groups` now do.
