
# Goose Attack Report


## Plan Overview

| Action | Started | Stopped | Elapsed | Users |
| ------ | ------- | ------- | ------- | ----: |
| Increasing | 26-12-09 06:42:57 | 26-12-09 06:42:58 | 00:00:01 | 0 &rarr; 8 |
| Maintaining | 26-12-09 06:42:58 | 26-12-09 06:44:58 | 00:02:00 | 8 |
| Decreasing | 26-12-09 06:44:58 | 26-12-09 06:44:58 | 00:00:00 | 0 &larr; 8 |

## Request Metrics

| Method | Name | # Requests | # Fails | Average (ms) | Min (ms) | Max (ms) | RPS | Failures/s |
| ------ | ---- | ---------: | ------: | -----------: | -------: | -------: | --: | ---------: |
| GET | admin_content | 4879 | 0 | 37 | 20 | 615 | 40.66 | 0.00 |
| GET | edit_form | 4874 | 0 | 47 | 24 | 693 | 40.62 | 0.00 |
| GET | login_form | 6 | 0 | 71 | 12 | 206 | 0.05 | 0.00 |
| POST | login | 6 | 0 | 652 | 555 | 696 | 0.05 | 0.00 |
| POST | save | 4874 | 0 | 113 | 65 | 1451 | 40.62 | 0.00 |
|  | Aggregated | 14639 | 0 | 66 | 12 | 1451 | 121.99 | 0.00 |

## Response Time Metrics

| Method | Name | 50%ile (ms) | 60%ile (ms) | 70%ile (ms) | 80%ile (ms) | 90%ile (ms) | 95%ile (ms) | 99%ile (ms) | 100%ile (ms) |
| ------ | ---- | ----------: | ----------: | ----------: | ----------: | ----------: | ----------: | ----------: | -----------: |
| GET | admin_content | 30 | 32 | 34 | 36 | 42 | 53 | 234 | 615 |
| GET | edit_form | 38 | 40 | 41 | 44 | 52 | 67 | 330 | 693 |
| GET | login_form | 36 | 62 | 62 | 82 | 82 | 206 | 206 | 206 |
| POST | login | 676 | 684 | 684 | 692 | 692 | 696 | 696 | 696 |
| POST | save | 92 | 95 | 100 | 107 | 130 | 179 | 725 | 1,451 |
|  | Aggregated | 40 | 48 | 81 | 91 | 103 | 126 | 461 | 1,451 |

## Status Code Metrics

| Method | Name | Status Codes |
| ------ | ---- | ------------ |
| GET | admin_content | 4,879 [200] |
| GET | edit_form | 4,874 [200] |
| GET | login_form | 6 [200] |
| POST | login | 6 [200] |
| POST | save | 4,874 [200] |
|  | Aggregated | 14,639 [200] |

## Transaction Metrics

| Transaction | # Times Run | # Fails | Average (ms) | Min (ms) | Max (ms) | RPS | Failures/s |
| ----------- | ----------: | ------: | -----------: | -------: | -------: | --: | ---------: |
| **anonymous** |
| 0.0  | 0 | 0 | 0 | 0 | 0 | 0.00 | 0.00 |
| 0.1  | 0 | 0 | 0 | 0 | 0 | 0.00 | 0.00 |
| 0.2  | 0 | 0 | 0 | 0 | 0 | 0.00 | 0.00 |
| 0.3  | 0 | 0 | 0 | 0 | 0 | 0.00 | 0.00 |
| 0.4  | 0 | 0 | 0 | 0 | 0 | 0.00 | 0.00 |
| **search** |
| 1.0  | 0 | 0 | 0 | 0 | 0 | 0.00 | 0.00 |
| **editor** |
| 2.0  | 6 | 0 | 780 | 657 | 926 | 0.05 | 0.00 |
| 2.1  | 4874 | 0 | 198 | 118 | 1931 | 40.62 | 0.00 |
| 2.2  | 8 | 0 | 0.01 | 0 | 0.04 | 0.07 | 0.00 |
|  Aggregated | 4888 | 0 | 198 | 0 | 1931 | 40.73 | 0.00 |

## Scenario Metrics

| Scenario | # Users | # Times Run | Average (ms) | Min (ms) | Max (ms) | Scenarios/s | Iterations |
| ----------- | ------: | ----------: | -----------: | -------: | -------: | ----------: | ---------: |
| anonymous | 0 | 0 | 0 | 0  | 0 | 0.00 | 0.00 |
| search | 0 | 0 | 0 | 0  | 0 | 0.00 | 0.00 |
| editor | 8 | 4866 | 198 | 118  | 1931 | 40.55 | 608.25 |
| Aggregated | 8 | 4866 | 198 | 118  | 1931 | 40.55 | 608.25 |
