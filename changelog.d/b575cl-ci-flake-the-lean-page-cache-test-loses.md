**The Lean page cache test keeps one Redis connection.**
`the_rust_page_cache_agrees_with_the_lean_model` opened a new connection each
time it deleted keys, about 55,000 in a run of 20,000 cases. In CI, Redis runs
in a container behind Docker's port proxy, which opens a second connection for
each, and a closed one of those keeps its local port for a minute. A runner
fast enough to open 28,232 of them within that minute, all the ports Linux
hands out by default, had none left, and the test failed with "Multiplexed
connection driver unexpectedly terminated". The test now opens one connection
and uses it for every key it deletes. The page cache itself already shared one.
