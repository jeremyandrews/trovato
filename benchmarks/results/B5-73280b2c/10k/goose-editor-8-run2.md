
# Goose Attack Report


## Plan Overview

| Action | Started | Stopped | Elapsed | Users |
| ------ | ------- | ------- | ------- | ----: |
| Increasing | 26-12-09 06:45:18 | 26-12-09 06:45:19 | 00:00:01 | 0 &rarr; 8 |
| Maintaining | 26-12-09 06:45:19 | 26-12-09 06:47:20 | 00:02:01 | 8 |
| Decreasing | 26-12-09 06:47:20 | 26-12-09 06:47:20 | 00:00:00 | 0 &larr; 8 |

## Request Metrics

| Method | Name | # Requests | # Fails | Average (ms) | Min (ms) | Max (ms) | RPS | Failures/s |
| ------ | ---- | ---------: | ------: | -----------: | -------: | -------: | --: | ---------: |
| GET | admin_content | 4464 | 0 | 40 | 21 | 612 | 37.20 | 0.00 |
| GET | edit_form | 4456 | 0 | 52 | 24 | 665 | 37.13 | 0.00 |
| GET | login_form | 8 | 0 | 175 | 15 | 385 | 0.07 | 0.00 |
| POST | login | 8 | 0 | 571 | 462 | 949 | 0.07 | 0.00 |
| POST | save | 4456 | 0 | 123 | 48 | 874 | 37.13 | 0.00 |
|  | Aggregated | 13392 | 0 | 72 | 15 | 949 | 111.60 | 0.00 |

## Response Time Metrics

| Method | Name | 50%ile (ms) | 60%ile (ms) | 70%ile (ms) | 80%ile (ms) | 90%ile (ms) | 95%ile (ms) | 99%ile (ms) | 100%ile (ms) |
| ------ | ---- | ----------: | ----------: | ----------: | ----------: | ----------: | ----------: | ----------: | -----------: |
| GET | admin_content | 32 | 34 | 36 | 40 | 52 | 72 | 218 | 612 |
| GET | edit_form | 40 | 42 | 44 | 49 | 64 | 95 | 387 | 665 |
| GET | login_form | 138 | 185 | 261 | 261 | 313 | 385 | 385 | 385 |
| POST | login | 518 | 537 | 537 | 537 | 545 | 949 | 949 | 949 |
| POST | save | 97 | 101 | 107 | 119 | 159 | 230 | 717 | 874 |
|  | Aggregated | 43 | 59 | 87 | 96 | 113 | 153 | 506 | 949 |

## Status Code Metrics

| Method | Name | Status Codes |
| ------ | ---- | ------------ |
| GET | admin_content | 4,464 [200] |
| GET | edit_form | 4,456 [200] |
| GET | login_form | 8 [200] |
| POST | login | 8 [200] |
| POST | save | 4,456 [200] |
|  | Aggregated | 13,392 [200] |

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
| 2.0  | 8 | 0 | 789 | 562 | 1050 | 0.07 | 0.00 |
| 2.1  | 4456 | 0 | 216 | 98 | 1164 | 37.13 | 0.00 |
| 2.2  | 8 | 0 | 0 | 0 | 0 | 0.07 | 0.00 |
|  Aggregated | 4472 | 0 | 217 | 0 | 1164 | 37.27 | 0.00 |

## Scenario Metrics

| Scenario | # Users | # Times Run | Average (ms) | Min (ms) | Max (ms) | Scenarios/s | Iterations |
| ----------- | ------: | ----------: | -----------: | -------: | -------: | ----------: | ---------: |
| anonymous | 0 | 0 | 0 | 0  | 0 | 0.00 | 0.00 |
| search | 0 | 0 | 0 | 0  | 0 | 0.00 | 0.00 |
| editor | 8 | 4448 | 216 | 125  | 1164 | 37.07 | 556.00 |
| Aggregated | 8 | 4448 | 216 | 125  | 1164 | 37.07 | 556.00 |
