## The media browse API pages by cursor

`GET /api/v1/media/browse` no longer takes a page number: `page` above 1, or an
`offset` above 0, answers 400. A client that pages through it follows the
answer's `next` with `after` instead; the first page, and every key an entry
had, are as before. Search a client's code for `media/browse` and `page=` to
tell whether it is affected. The kernel's own pickers are changed already.
