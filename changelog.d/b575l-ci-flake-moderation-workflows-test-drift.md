CI test fix: `moderation_workflows_test` no longer sits at the edge of its
time budget.

It measured 16.0 s and 15.4 s against a 15 s limit on a slow runner. Its
export and import roundtrip test, which works only in two scratch databases,
held the file wide lock through two full migrations (about 4.7 s) and made the
other tests wait. It no longer takes that lock; the slowest of ten local runs
fell from 13.5 s to 9.3 s with every assertion kept.
