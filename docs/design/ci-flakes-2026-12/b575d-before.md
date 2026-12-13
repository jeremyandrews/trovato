# B575d: where `zz_operator_cli_test` spent its time, before

Source: reading the target at main `cb083421`; the CI timing artifacts of run
48734517363 and a local instrumented run could not be taken in the
environment this change was written in (no GitHub credential, no PostgreSQL
server). The figures below are therefore the ones the repository records, and
the table of per test times is to be filled from the head CI run's artifacts.

| Figure | Value | Source |
| --- | --- | --- |
| Target time, both passes, main | 666.6 s | run 48734517363 |
| Target time, a branch on a slower runner | 699.2 s | run 48740001872 |
| Budget at the time of those runs (twice a 336.8 s `@target` line; the line has since been raised to 744.9 s by another change, which this one is to lower to the measured figure) | 673.6 s | `.config/slow-tests.txt` history |

What the code says costs time:

- 16 tests held `CLEARING` for their whole body. Under libtest they run one at
  a time and each reported time includes its wait, so the target total is
  about the sum of those tests' waits stacked on their work.
- All 39 tests that start from a migrated database created a database and ran
  every kernel migration, twice per CI run.

The hypothesis (lock wait plus migration over a third of the total) is not
measured here. The after document states what the head CI run measured.
