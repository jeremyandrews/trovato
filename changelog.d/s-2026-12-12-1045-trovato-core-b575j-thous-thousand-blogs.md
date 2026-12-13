`tenant_isolation_test::a_thousand_blogs_cost_no_statement_per_request` no
longer fails now and then with 15 statements on the last of 1,000 blogs
against 14 on the first, and a blog on a network of more than 64 blogs keeps
its menus cached.

The test compares warm requests, but it shared its process, its Redis and its
fixture item type with the other tests of its binary, and three things they do
made the measured page one statement longer for as long as they lasted. The
config menu cache is one per process, and every item update, URL alias or menu
write of a neighbouring test emptied it at once, so the page read `menu_link`
again; their cache generation bumps reached the measured apps through the
shared Redis; and the group tests hold a network group type over that fixture
type for seconds at a time, during which every blog's item page of it reads
its group facts. Any of them lasting through the last blog's samples gave the
failure. The measurement now runs in a process of its own, started by the test
for itself alone, with its apps on a Redis database of their own and its posts
of an item type of their own; nothing is serialised and its assertion is
unchanged. A new test,
`a_neighbours_cache_clears_never_reach_the_thousand_blogs_measurement`, clears
the menus every 25 ms and holds such a group type beside the measurement, and
requires every sample of every warm page to have read its menus from the cache
and those of its posts' pages no group facts; it failed while the measurement shared the process,
and again while its posts were of the shared type. On failure the thousand
blogs test now prints both statement lists and their difference.

The hunt also found the config menu cache held only 64 entries. Once 64 busy
blogs' menus were in it, its admission policy refused a newly read blog's
entry on every request, so that blog read `menu_link` on each one: on a hosted
network with more than 64 busy blogs, an extra statement per request on a blog
read less often than they are. It is now bounded by what it holds instead, half
a million links and aliases, so every blog of a large network fits while a few
blogs with very large menus cannot grow it past that. Unit tests force it: a new blog read after eighty busy ones loaded
its menus on 21 of 21 reads, and 936 of 1,000 blogs lost their entries.
