A test fixture that waited for its turn to make a plugin's tables could hold up
another process's index build for as long as it waited, and so fail the test that
says it does not. It asked for its lock again and again inside one open
transaction, and `CREATE INDEX CONCURRENTLY` waits for the end of every
transaction in which it meets a snapshot, not only for the snapshot. It now asks
outside a transaction. The test runs on a database of its own, where no other
process can hold up its index, and reports the build's error and the sessions in
its way.
