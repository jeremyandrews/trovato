# Relationship gathers at scale (B379b)

First full run (superseded below once tuned). Two budgets missed with only 50 of the 200 sampled viewers warmed:

| Cohort | Query | p50 ms | p95 ms | max ms | Budget p95 ms | Met |
| --- | --- | ---: | ---: | ---: | ---: | --- |
| active | Q1 follow feed, page 1 | 10.07 | 41.12 | 45.39 | 20 | NO |
| active | Q2 follow feed, page 10 | 19.96 | 62.86 | 71.21 | 60 | NO |
| active | Q3 or feed, page 1 | 9.67 | 36.00 | 53.17 | 50 | yes |
| active | Q4 count of Q1 | 11.08 | 44.21 | 50.05 | 100 | yes |
| active | Q1 through GatherService | 29.10 | 66.07 | 104.60 | 100 | yes |
| sparse | Q1 follow feed, page 1 | 7.54 | 12.58 | 21.26 | 20 | yes |
| sparse | Q2 follow feed, page 10 | 6.38 | 10.12 | 23.41 | 60 | yes |
| sparse | Q3 or feed, page 1 | 13.02 | 45.82 | 49.66 | 50 | yes |
| sparse | Q4 count of Q1 | 4.81 | 7.24 | 61.84 | 100 | yes |
| sparse | Q1 through GatherService | 15.15 | 35.31 | 48.49 | 100 | yes |
