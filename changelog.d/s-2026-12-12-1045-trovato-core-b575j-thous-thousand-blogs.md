`tenant_isolation_test::a_thousand_blogs_cost_no_statement_per_request` no
longer fails now and then with 15 statements on the last of 1,000 blogs
against 14 on the first, and a blog on a network of more than 64 blogs keeps
its menus cached.

The test compares warm requests, but it shared its process and its Redis with
the other tests of its binary. The config menu cache is one per process, and
every item update, URL alias or menu write of a neighbouring test emptied it
at once, so the measured page read `menu_link` again; their cache generation
bumps reached the measured apps through the shared Redis too. A burst of such
writes during the last blog's samples made most of them one statement longer.
The measurement now runs in a process of its own, started by the test for
itself alone, with its apps on a Redis database of their own; nothing is
serialised and its assertion is unchanged. A new test,
`a_neighbours_cache_clears_never_reach_the_thousand_blogs_measurement`, clears
the menus every 5 ms beside the measurement and requires every warm page to
have read them from the cache; it failed while the measurement shared the
process. On failure the thousand blogs test now prints both statement lists
and their difference.

The hunt also found the config menu cache held only 64 entries. Once 64 busy
blogs' menus were in it, its admission policy refused a newly read blog's
entry on every request, so that blog read `menu_link` on each one: on a hosted
network, an extra statement per request on every blog beyond the busiest 64.
It now holds 100,000, the per blog capacity of the front page and content type
caches. Two unit tests force it: a new blog read after eighty busy ones loaded
its menus on 21 of 21 reads, and 936 of 1,000 blogs lost their entries.
