On a site where no enabled plugin decides item access, a gather page is now one
count and one page query, and its total and pager cover the whole result
instead of stopping at the 1,000 candidate scan. A listing of 3,569 items says
3,569 and pages to its end.

The root cause was that every item gather ran the per row access scan even
after the kernel's access rule became an exact SQL predicate, so the scan cost
rows and capped the count where it could not change the answer. A gather now
puts that predicate, the one search already used, in its own query when no
plugin active on the site implements `tap_item_access`. A site with such a
plugin keeps the scan as it was; `trovato_blog` and `trovato_media` are two.
