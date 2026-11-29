
# Goose Attack Report


## Plan Overview

| Action | Started | Stopped | Elapsed | Users |
| ------ | ------- | ------- | ------- | ----: |
| Increasing | 26-11-29 12:08:18 | 26-11-29 12:08:26 | 00:00:08 | 0 &rarr; 8 |
| Maintaining | 26-11-29 12:08:26 | 26-11-29 12:10:27 | 00:02:01 | 8 |
| Decreasing | 26-11-29 12:10:27 | 26-11-29 12:10:27 | 00:00:00 | 0 &larr; 8 |

## Request Metrics

| Method | Name | # Requests | # Fails | Average (ms) | Min (ms) | Max (ms) | RPS | Failures/s |
| ------ | ---- | ---------: | ------: | -----------: | -------: | -------: | --: | ---------: |
| GET | admin_content | 2739 | 0 | 85 | 17 | 198 | 22.82 | 0.00 |
| GET | edit_form | 2746 | 0 | 80 | 12 | 196 | 22.88 | 0.00 |
| POST | save | 2746 | 3 | 185 | 44 | 401 | 22.88 | 0.03 |
|  | Aggregated | 8231 | 3 | 117 | 12 | 401 | 68.59 | 0.03 |

## Response Time Metrics

| Method | Name | 50%ile (ms) | 60%ile (ms) | 70%ile (ms) | 80%ile (ms) | 90%ile (ms) | 95%ile (ms) | 99%ile (ms) | 100%ile (ms) |
| ------ | ---- | ----------: | ----------: | ----------: | ----------: | ----------: | ----------: | ----------: | -----------: |
| GET | admin_content | 95 | 96 | 98 | 100 | 102 | 106 | 189 | 198 |
| GET | edit_form | 91 | 93 | 94 | 96 | 99 | 102 | 185 | 196 |
| POST | save | 194 | 198 | 200 | 204 | 216 | 301 | 309 | 401 |
|  | Aggregated | 97 | 101 | 120 | 189 | 200 | 206 | 305 | 401 |

## Status Code Metrics

| Method | Name | Status Codes |
| ------ | ---- | ------------ |
| GET | admin_content | 2,739 [200] |
| GET | edit_form | 2,746 [200] |
| POST | save | 2,746 [200] |
|  | Aggregated | 8,231 [200] |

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
| 2.0  | 0 | 0 | 0 | 0 | 0 | 0.00 | 0.00 |
| 2.1  | 2746 | 3 | 351 | 205 | 700 | 22.88 | 0.03 |
|  Aggregated | 2746 | 3 | 351 | 205 | 700 | 22.88 | 0.03 |

## Scenario Metrics

| Scenario | # Users | # Times Run | Average (ms) | Min (ms) | Max (ms) | Scenarios/s | Iterations |
| ----------- | ------: | ----------: | -----------: | -------: | -------: | ----------: | ---------: |
| anonymous | 0 | 0 | 0 | 0  | 0 | 0.00 | 0.00 |
| search | 0 | 0 | 0 | 0  | 0 | 0.00 | 0.00 |
| editor | 8 | 2738 | 351 | 205  | 700 | 22.82 | 342.25 |
| Aggregated | 8 | 2738 | 351 | 205  | 700 | 22.82 | 342.25 |

## Error Metrics

| Method | Name |  #  | Error |
| ------ | ---- | --: | ----- |
| POST | save | 3 | save did not redirect to the content list with the new title |
