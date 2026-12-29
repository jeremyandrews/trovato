Tests only: `timer_test` no longer fails on a slow runner. Its limits measured
the time from a timer's slot to its handler, which includes any stall of the
machine after the scheduler had claimed the timer on time. In the CI failure
the claim came 3 ms after the slot and the handler ran 1310 ms later. The tests
now compare each fire with the schedule and with the events that could have
caused it, and wait for a state instead of a fixed sleep. The test of the
`NOTIFY` wake-up also waits for the `LISTEN` connection, whose own wake-up
could stand in for the one under test.
