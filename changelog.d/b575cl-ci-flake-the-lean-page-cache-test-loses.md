**The Lean page cache test keeps one Redis connection.**
`the_rust_page_cache_agrees_with_the_lean_model` opened a new connection each
time it deleted keys, about 55,000 in a run of 20,000 cases, and now and then
failed in CI with "Multiplexed connection driver unexpectedly terminated". With
Redis in a container behind Docker's port proxy, as in CI, and fewer local
ports, the same failure follows when the proxy runs out of them: it opens a
second connection for each, and a closed one keeps its port for a minute.
Nothing was measured on the CI machines, but their failed runs stopped after
about 28,000 connections, and Linux hands out 28,232 ports by default. The test
now opens one connection and uses it for every key it deletes. The page cache
itself already shared one.
