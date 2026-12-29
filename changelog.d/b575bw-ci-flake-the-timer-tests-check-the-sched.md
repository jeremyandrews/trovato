Tests only: `timer_test` no longer fails on a slow runner. Its limits measured
the time from a timer's slot to its handler, which includes any stall of the
machine after the scheduler had claimed the timer on time. In the CI failure
the claim came 3 ms after the slot and the handler ran 1310 ms later. The tests
now compare each fire with the schedule and wait for a state instead of a fixed
sleep. The wake-up each test is about is also the only one that can reach its
loop: a test can put the scheduler's safety recheck out of reach and give it a
`NOTIFY` channel of its own, and a scheduler limited to some owners ignores
writes for the others. A server's scheduler behaves as before.
