
# Goose Attack Report


## Plan Overview

| Action | Started | Stopped | Elapsed | Users |
| ------ | ------- | ------- | ------- | ----: |
| Increasing | 26-12-09 06:47:40 | 26-12-09 06:47:41 | 00:00:01 | 0 &rarr; 8 |
| Maintaining | 26-12-09 06:47:41 | 26-12-09 06:49:41 | 00:02:00 | 8 |
| Decreasing | 26-12-09 06:49:41 | 26-12-09 06:49:41 | 00:00:00 | 0 &larr; 8 |

## Request Metrics

| Method | Name | # Requests | # Fails | Average (ms) | Min (ms) | Max (ms) | RPS | Failures/s |
| ------ | ---- | ---------: | ------: | -----------: | -------: | -------: | --: | ---------: |
| GET | admin_content | 4502 | 0 | 41 | 20 | 635 | 37.52 | 0.00 |
| GET | edit_form | 4503 | 0 | 49 | 25 | 693 | 37.52 | 0.00 |
| GET | login_form | 2 | 0 | 13 | 12 | 14 | 0.02 | 0.00 |
| POST | login | 2 | 0 | 298 | 291 | 305 | 0.02 | 0.00 |
| POST | save | 4503 | 0 | 123 | 59 | 1066 | 37.52 | 0.00 |
|  | Aggregated | 13512 | 0 | 71 | 12 | 1066 | 112.60 | 0.00 |

## Response Time Metrics

| Method | Name | 50%ile (ms) | 60%ile (ms) | 70%ile (ms) | 80%ile (ms) | 90%ile (ms) | 95%ile (ms) | 99%ile (ms) | 100%ile (ms) |
| ------ | ---- | ----------: | ----------: | ----------: | ----------: | ----------: | ----------: | ----------: | -----------: |
| GET | admin_content | 32 | 34 | 36 | 40 | 52 | 71 | 301 | 635 |
| GET | edit_form | 40 | 42 | 44 | 49 | 62 | 89 | 289 | 693 |
| GET | login_form | 12 | 12 | 12 | 14 | 14 | 14 | 14 | 14 |
| POST | login | 291 | 291 | 291 | 305 | 305 | 305 | 305 | 305 |
| POST | save | 97 | 102 | 109 | 122 | 161 | 226 | 725 | 1,066 |
|  | Aggregated | 43 | 57 | 86 | 96 | 114 | 153 | 457 | 1,066 |

## Status Code Metrics

| Method | Name | Status Codes |
| ------ | ---- | ------------ |
| GET | admin_content | 4,502 [200] |
| GET | edit_form | 4,503 [200] |
| GET | login_form | 2 [200] |
| POST | login | 2 [200] |
| POST | save | 4,503 [200] |
|  | Aggregated | 13,512 [200] |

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
| 2.0  | 2 | 0 | 342 | 333 | 351 | 0.02 | 0.00 |
| 2.1  | 4503 | 0 | 214 | 118 | 1213 | 37.52 | 0.00 |
| 2.2  | 8 | 0 | 0 | 0 | 0 | 0.07 | 0.00 |
|  Aggregated | 4513 | 0 | 214 | 0 | 1213 | 37.61 | 0.00 |

## Scenario Metrics

| Scenario | # Users | # Times Run | Average (ms) | Min (ms) | Max (ms) | Scenarios/s | Iterations |
| ----------- | ------: | ----------: | -----------: | -------: | -------: | ----------: | ---------: |
| anonymous | 0 | 0 | 0 | 0  | 0 | 0.00 | 0.00 |
| search | 0 | 0 | 0 | 0  | 0 | 0.00 | 0.00 |
| editor | 8 | 4495 | 214 | 118  | 1213 | 37.46 | 561.88 |
| Aggregated | 8 | 4495 | 214 | 118  | 1213 | 37.46 | 561.88 |
