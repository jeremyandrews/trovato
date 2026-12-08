
# Goose Attack Report


## Plan Overview

| Action | Started | Stopped | Elapsed | Users |
| ------ | ------- | ------- | ------- | ----: |
| Increasing | 26-12-08 20:45:56 | 26-12-08 20:45:57 | 00:00:01 | 0 &rarr; 8 |
| Maintaining | 26-12-08 20:45:57 | 26-12-08 20:47:57 | 00:02:00 | 8 |
| Decreasing | 26-12-08 20:47:57 | 26-12-08 20:47:59 | 00:00:02 | 0 &larr; 8 |

## Request Metrics

| Method | Name | # Requests | # Fails | Average (ms) | Min (ms) | Max (ms) | RPS | Failures/s |
| ------ | ---- | ---------: | ------: | -----------: | -------: | -------: | --: | ---------: |
| GET | admin_content | 7080 | 0 | 21 | 13 | 229 | 59.00 | 0.00 |
| GET | edit_form | 7085 | 0 | 32 | 19 | 482 | 59.04 | 0.00 |
| GET | login_form | 1 | 0 | 11 | 11 | 11 | 0.01 | 0.00 |
| POST | login | 1 | 0 | 113 | 113 | 113 | 0.01 | 0.00 |
| POST | save | 7085 | 0 | 84 | 55 | 1597 | 59.04 | 0.00 |
|  | Aggregated | 21252 | 0 | 46 | 11 | 1597 | 177.10 | 0.00 |

## Response Time Metrics

| Method | Name | 50%ile (ms) | 60%ile (ms) | 70%ile (ms) | 80%ile (ms) | 90%ile (ms) | 95%ile (ms) | 99%ile (ms) | 100%ile (ms) |
| ------ | ---- | ----------: | ----------: | ----------: | ----------: | ----------: | ----------: | ----------: | -----------: |
| GET | admin_content | 20 | 21 | 23 | 24 | 26 | 28 | 33 | 229 |
| GET | edit_form | 31 | 32 | 34 | 36 | 38 | 41 | 49 | 482 |
| GET | login_form | 11 | 11 | 11 | 11 | 11 | 11 | 11 | 11 |
| POST | login | 113 | 113 | 113 | 113 | 113 | 113 | 113 | 113 |
| POST | save | 80 | 86 | 90 | 93 | 98 | 102 | 121 | 1,597 |
|  | Aggregated | 31 | 36 | 65 | 75 | 90 | 96 | 107 | 1,597 |

## Status Code Metrics

| Method | Name | Status Codes |
| ------ | ---- | ------------ |
| GET | admin_content | 7,080 [200] |
| GET | edit_form | 7,085 [200] |
| GET | login_form | 1 [200] |
| POST | login | 1 [200] |
| POST | save | 7,085 [200] |
|  | Aggregated | 21,252 [200] |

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
| 2.0  | 1 | 0 | 149 | 149 | 149 | 0.01 | 0.00 |
| 2.1  | 7085 | 0 | 138 | 96 | 2017 | 59.04 | 0.00 |
| 2.2  | 8 | 0 | 0 | 0 | 0 | 0.07 | 0.00 |
|  Aggregated | 7094 | 0 | 137 | 0 | 2017 | 59.12 | 0.00 |

## Scenario Metrics

| Scenario | # Users | # Times Run | Average (ms) | Min (ms) | Max (ms) | Scenarios/s | Iterations |
| ----------- | ------: | ----------: | -----------: | -------: | -------: | ----------: | ---------: |
| anonymous | 0 | 0 | 0 | 0  | 0 | 0.00 | 0.00 |
| search | 0 | 0 | 0 | 0  | 0 | 0.00 | 0.00 |
| editor | 8 | 7077 | 136 | 96  | 1915 | 58.98 | 884.62 |
| Aggregated | 8 | 7077 | 136 | 96  | 1915 | 58.98 | 884.62 |
