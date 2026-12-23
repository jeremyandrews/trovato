# Goose load test records

The `goose` plugin gives a site five content types for keeping the record of
load tests: the sites under test, the scenarios, each test run, the results
per endpoint, and comparisons between runs. It does not run a load test, and
nothing fills these items for you: you, or a script of your own, create them
like any other item. The load test itself is the separate `trovato-loadtest`
tool (see [More](#more)).

**On by default:** no. The default applies only when a site first discovers
the plugin; turn it on or off at **Plugins** (`/admin/plugins`) or with
`trovato plugin enable goose` / `trovato plugin disable goose`.

## Configuring it

There is nothing to configure: no settings, no environment variables and no
admin screen of its own. Once enabled, the types appear under **Content, Add
content** (`/admin/content/add`):

| Type | Holds |
|---|---|
| Site (`goose_site`) | a target: name, base URL, description, environment |
| Scenario (`goose_scenario`) | a target site, user count, hatch rate, duration, task configuration |
| Test Run (`goose_test_run`) | a target site, start and end time, configuration, status, aggregate metrics |
| Endpoint Result (`goose_endpoint_result`) | a test run, URL pattern, method, request and error counts, average, p50, p90, p95 and p99 in milliseconds, requests per second |
| Comparison (`goose_comparison`) | a name, the run ids it compares, annotations |

The plugin also declares two menu entries, **Test Runs** (`/test-runs`) and
**Sites** (`/sites`), but no page serves either path, so both answer
"not found". To list these items, build a gather of your own.

The plugin's migration adds two roles the first time it runs (at the latest
when the plugin is enabled): `goose_operator`, given every permission below
and `access content`, and `goose_viewer`, given only `access content`.

## Permissions

For each of the five types (`goose_site`, `goose_scenario`, `goose_test_run`,
`goose_endpoint_result`, `goose_comparison`), four permissions, written with
the type's machine name in place of `<type>`:

- `view <type> content`: see unpublished items of that type. Published items
  need only `access content`.
- `create <type> content`: create items of that type.
- `edit <type> content`: edit any item of that type.
- `delete <type> content`: delete any item of that type.

## With nothing configured

The five content types and two roles exist and nothing else happens. The
plugin reaches no host interface: it sends nothing, stores nothing on its own
and runs nothing in the background.

## More

- [Measuring a performance fix](../performance/MEASURING.md): how the Goose
  load test is actually run, with `trovato-loadtest`.
