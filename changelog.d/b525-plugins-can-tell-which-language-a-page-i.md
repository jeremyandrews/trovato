A plugin can now read the language a request is rendered in: as
`ApiRequest::language` on its own routes, and through the new `language`
function of `request-context` (`host::request_language()`) in any tap, which
also gives the prefix a local link takes, the site's default language and its
languages. `tap_item_view` now receives the item in the reader's language, on an
item's page and on a profile, so what a view plugin adds to a page under `/it/`,
such as the structured data of `trovato_seo`, is made from the Italian title and
fields. A plugin that reads neither works as it did. A plugin that looks other
items up by a field it is given in `tap_item_view` must use the item's id or its
stored value instead, as `trovato_series` now does: the box of a translated
series shows its translated name and still finds its posts.

The negotiated language lived only in a kernel task local and a request
extension that no host call exposed, and the item route put the translation over
the item after the view tap had already run on the stored one. The translation
is now laid over the item where it is loaded for viewing, before the fields the
viewer may not see are dropped, so a restricted field that only a translation
holds reaches neither a plugin nor the page.
