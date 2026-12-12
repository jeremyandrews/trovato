A blog on a network of more than 64 blogs keeps its menus cached, and
`tenant_isolation_test::a_thousand_blogs_cost_no_statement_per_request` no
longer fails now and then with 15 statements on the last blog against 14 on
the first.

The config menu cache (`menu::navigation`), one per process and keyed by blog,
stage and language, held 64 entries. Once 64 blogs' menus were in it, its
admission policy refused a newly read blog's entry for as long as the blogs
already cached were read more often, so every request on that blog read
`menu_link` again. On a hosted network that is an extra statement per request
on most blogs; in the test it was the last blog's samples, taken while the
other tests of the binary kept the cache full of busier blogs. The cache now
holds 100,000 entries, the per blog capacity the front page and content type
caches already use. Two unit tests force the failure: a new blog read after
eighty busy ones loaded its menus on 21 of 21 reads, and 936 of 1,000 blogs
lost their entries. The thousand blogs test now prints both statement lists
and their difference when the counts differ.
