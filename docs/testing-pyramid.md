# The test pyramid

How Trovato's tests split across unit, integration and end to end scope,
which integration tests are really unit tests, and what it would take to move
them down. Measured for B439. Everything under "Candidates", "Seams worth
building" and "Proposed follow on work" is a proposal: no test was moved for
this document.

## Definitions

A test has a **scope**, decided by what it asserts:

- **Unit**: one behaviour, usually of one function or type, with inputs built
  in memory.
- **Integration**: subsystems across a process boundary: Postgres (a query's
  filtering, a constraint, a migration, a lock), Redis, the filesystem, an S3
  store, the WASM host running a real plugin, a real socket or process.
- **End to end**: a full HTTP request and response through the app's router:
  status, redirects, headers, cookies, CSRF, the page as a whole.

A test also has a **tool**: a `#[test]` in `src/`, a target in
`crates/*/tests/`, a `TestApp`. The two are different questions. A test that
checks one pure function is a unit test even when it sits in
`crates/kernel/tests/` and boots a `TestApp`.

The rule: decide the scope first, then pick the lightest tool that covers it.
The default is a `#[test]` in `src/`, beside the code. A target in
`crates/*/tests/` is for integration and end to end scope; a `TestApp` is for
a test that needs the database, Redis or the plugins it builds.

## The census

`scripts/test-pyramid-report.sh` reads the source of every test in the
workspace (no build, no database) and records its package, target, kind and
what it uses. Its header comment lists the patterns it matches: an HTTP
request through the app is `http` (end to end); a `TestApp`, another
`common::` fixture or a direct handle on Postgres, Redis, the WASM host, S3,
a socket or the kernel binary is `services` (integration); neither is
`none`, which is unit unless the test touches the filesystem, a process or
a socket, when it is integration. Doc tests are unit.
`scripts/ci-scripts-test.sh` runs it on a made up tree, so a change to the
patterns that miscounts fails CI.

Measured at commit f1ce5cc1 (2026-12-03). The hand reading and the CI
timings further down are from 7778ca53, two merges of `main` earlier. Those
added 23 tests, three of them to `zero_downtime_test`, one of the 60
targets read by hand; its reading covers the 33 tests it had then.

```sh
./scripts/test-pyramid-report.sh /tmp/tests.csv
```

```
Test pyramid census: 7652 tests

kind           tests      %      unit   integ     e2e
lib             2731   35.7      2559     170       2
bin             2376   31.1      2205     169       2
doc                9    0.1         9       0       0
integration     2536   33.1       180     893    1463
total           7652  100.0      4953    1232    1467

scope                                tests      %
unit                                  4953   64.7
integration                           1232   16.1
end to end                            1467   19.2

integration targets           targets   tests  unit tests     weight s  unlisted
only unit tests                    11     136         136          6.5         1
no unit, integration               67     465           0        585.1         2
integration and unit tests         14     134          28        140.2         1
no unit, e2e                      205    1715           0       1253.4         8
e2e and unit tests                 12      86          16         63.4         0
all                               309    2536         180       2048.6        12
```

`weight s` is the sum of the targets' lines in `.config/ci-test-weights.txt`
(both passes on CI); `unlisted` targets have no line and run at `@default`.

What the table says:

- **The `bin` row is duplicates.** `crates/kernel/src/main.rs` declares the
  kernel's modules again (`mod access;` and 49 more) instead of using the
  library, so all 2,352 of the kernel binary's unit tests are the same tests
  as the library's, compiled a second time and run a second time (the
  other binaries' 24 are not duplicates). Without them the census is 5,300
  tests: 2,771 unit (52.3%), 1,064 integration (20.1%) and 1,465 end to
  end (27.6%).
- **Unit tests are cheap; binaries are not.** In CI run 47029921885 (the
  `main` push of 7778ca53), nextest ran the 2,724 library unit tests in
  19.9 s (shard 1's JUnit report) and the 2,369 binary unit tests in 25.6 s
  (shard 2's). Shard 2's binary unit step took 309 s from start to end, so
  at most about 280 s of it was building and linking the binaries' test
  harnesses: almost all of that is the kernel binary's copy of the kernel,
  but the step also builds the other binaries, and the timing does not
  separate them.
- **The script is a first pass.** On the 895 tests read by hand below it
  agreed with the reader on 762 (85%). It cannot see a unit assertion behind
  a fixture: of the 80 tests the reader found to be unit, it had marked 60 as
  integration or end to end.

The cross check against cargo, on the same commit: `cargo test --workspace
-- --list` lists 7,650 tests on macOS; the script counts 7,652. The two are
`file::migrate::tests::a_name_that_is_not_utf8_is_reported_not_copied_under_a_guess`,
which is `#[cfg(target_os = "linux")]` and so absent from a macOS list, in
the library and in the binary. Every other test name matches.

## Candidates

The 40 integration targets with the highest weight in
`.config/ci-test-weights.txt` (793 tests, 984 s of weight), and 20 more
chosen at random (102 tests): the 20 targets, outside those 40, that sort
first by the SHA-256 of `B439 <package>::<target>`. Every test in them was
read by hand and given the scope its assertions need:

| Sample | Tests | Unit | Integration | End to end |
| --- | --- | --- | --- | --- |
| Top 40 by weight | 793 | 63 | 376 | 354 |
| Random 20 | 102 | 17 | 26 | 59 |
| All 60 | 895 | 80 | 402 | 413 |

A test whose assertion is about files shipped on disk (a stylesheet rule,
`kernel.wit`, a theme's templates) is integration: it crosses the
filesystem. A file that only carries a test's input (a JSON case list, a
temporary directory holding a manifest) does not make it so.

The seams named below, and in the table's Seam column:

- **S1** a pure function buried in a handler or service, which can be
  extracted and called directly.
- **S2** a value built by saving a row only so a function can read it back:
  persistence used as a data carrier.
- **S3** the clock, randomness or the environment read directly, not through
  a narrow trait a test can stub.
- **S4** a storage read or write with no trait in front of it, so no in
  memory fake can stand in.
- **S5** a plugin enabled or WASM compiled only to reach kernel code that
  does not depend on it.
- **N:lazy-pool** the code takes a `PgPool` but refuses before any query, so
  `PgPool::connect_lazy` can stand in today; no production change.
- **ALREADY** no change needed: the test uses nothing from the fixture, or
  the function it reaches is public and callable directly.

Every number in the Saved column is an **estimate**, in CI seconds over both
passes, from two sources: the target's weight in
`.config/ci-test-weights.txt` (W), and the per test times in the
`test-timings-shard-1` to `-4` artifacts of run 47029921885 (both passes,
`pass-N.tests`). For a test that uses a fixture today, it is W times the
test's share of its target's test time. For a test that already uses
nothing (census `uses` = none), it is 0: its own time moves with it into
`src/`. A target all of whose tests move also saves its binary build,
`@per_target` 3.2 s, split over its tests.

| # | Target | Test | Real scope | Seam | Saved, s (estimate) | Exercises | Why it boots the app today |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 1 | `export_stack_test` | `a_statement_is_exported_under_its_request_and_only_when_sampled` | unit | ALREADY | 3.20 | `trovato_kernel::telemetry::subscriber with export::provider` | does not; in-memory exporter, no DB |
| 2 | `owned_vocabulary_test` | `a_limited_reference_field_takes_only_the_owners_terms` | unit | S2 | 2.07 | `trovato_kernel::content::owned_vocabulary::check_item_terms` | category and term rows saved so the owner lookup reads them back |
| 3 | `plugin_mail_to_user_test` | `a_malformed_message_is_refused_as_send_to_site_contacts_refuses_it` | unit | S5 | 1.75 | `trovato_kernel::host::mail::validate` | reached only through the test_members WASM route |
| 4 | `ai_assistant_test` | `a_blank_temperature_on_the_admin_form_saves_as_unset` | unit | S1 | 1.52 | `trovato_kernel::routes::helpers::parse_optional_temperature via admin_ai_assistant form-to-config` | form POST through pipeline, then config reloaded from site_config |
| 5 | `user_directory_test` | `a_malformed_id_is_refused` | unit | S1 | 1.50 | `trovato_kernel::host::user::load_users_json` | reached through the test_members WASM route |
| 6 | `front_page_test` | `a_promoted_teaser_shows_its_body_under_either_field_name` | unit | S1 | 1.47 | `trovato_kernel::routes::front::render_promoted_listing teaser (content::body_field::body_field_name, field_text)` | saves promoted items and renders / to reach the per-item teaser HTML |
| 7 | `search_sentiment_test` | `a_reply_outside_the_three_labels_counts_nothing` | unit | ALREADY | 1.18 | `trovato_kernel::search::sentiment::parse_label` | HTTP followup plus stub provider plus worker only to reach the label parse |
| 8 | `appearance_test` | `the_stored_theme_is_read_at_start_and_a_missing_one_is_stock` | unit | S2 | 1.07 | `trovato_kernel::theme::registry::load_active (ThemeEngine::set_active fallback)` | site_config rows saved so load_active reads them back |
| 9 | `config_import_test` | `import_refuses_a_gather_tile_item_count_outside_one_to_fifty` | unit | S1 | 0.86 | `trovato_kernel::config_storage::yaml::deserialize_entity -> models::tile::gather_tile_items` | import_config needs a pool, storage and a dir |
| 10 | `import_delete_test` | `a_delete_naming_an_unknown_kind_is_refused` | unit | S1 | 0.81 | `trovato_kernel::import::record::delete_kind (via Record::bucket)` | reached only through import(&AppState), which opens a transaction first |
| 11 | `update_status_test` | `the_running_version_is_not_behind` | unit | S1 | 0.78 | `trovato_kernel::update_status::UpdateStatus::is_behind` | scratch DB plus loopback HTTP server only to feed a payload |
| 12 | `update_status_test` | `a_security_titled_release_is_stored_as_a_security_release` | unit | S1 | 0.76 | `trovato_kernel::update_status::fetch_and_store (is_security_title mapping)` | scratch DB plus loopback HTTP server only to feed a payload |
| 13 | `config_import_test` | `menu_link_import_fails_on_a_parent_cycle` | unit | S1 | 0.75 | `trovato_kernel::config_storage::yaml::validate_menu_link_parents (cycle walk)` | import_config needs a pool, storage and a dir |
| 14 | `update_status_test` | `a_malformed_tag_stores_nothing` | unit | S1 | 0.73 | `trovato_kernel::update_status::fetch_and_store (release-to-status mapping)` | scratch DB plus loopback HTTP server only to feed a payload |
| 15 | `update_status_test` | `a_prerelease_stores_nothing` | unit | S1 | 0.70 | `trovato_kernel::update_status::fetch_and_store (draft/prerelease skip)` | scratch DB plus loopback HTTP server only to feed a payload |
| 16 | `plugin_queue_v2_test` | `worker_reasons_other_json_retries_verbatim` | unit | ALREADY | 0.65 | `trovato_kernel::cron::worker_failure + trovato_sdk::QueueError::retry` | reason crosses real test_queue_result WASM and a DB drain to reach last_error |
| 17 | `access_decide_test` | `the_cases_reach_every_step_but_none` | unit | ALREADY | 0.64 | `trovato_kernel::access::AccessStep coverage of the case fixture` | does not; reads JSON fixture, no TestApp |
| 18 | `access_decide_test` | `every_variant_round_trips_through_json` | unit | ALREADY | 0.64 | `trovato_kernel::access::AccessFacts (serde) and decide_item_access` | does not; built in memory |
| 19 | `access_decide_test` | `every_hand_written_case_gets_its_expected_answer` | unit | ALREADY | 0.64 | `trovato_kernel::access::decide_item_access` | does not; reads JSON fixture, no TestApp |
| 20 | `access_decide_test` | `every_case_round_trips_through_json_unchanged` | unit | ALREADY | 0.64 | `trovato_kernel::access::AccessFacts and AccessDecision (serde)` | does not; reads JSON fixture, no TestApp |
| 21 | `access_decide_test` | `a_fact_left_out_does_not_parse` | unit | ALREADY | 0.64 | `trovato_kernel::access::AccessFacts (serde)` | does not; reads JSON fixture, no TestApp |
| 22 | `zz_operator_cli_test` | `queue_runner_disable_works_with_a_legacy_cycle` | unit | S2 | 0.59 | `trovato_kernel::cron::load_queue_runner_config clamp + QueueRunnerConfig::validate` | legacy site_config row saved only to be loaded, clamped and re-saved |
| 23 | `plugin_queue_v2_test` | `worker_reasons_permanent` | unit | ALREADY | 0.54 | `trovato_kernel::cron::worker_failure + trovato_sdk::QueueError::permanent` | reason crosses real test_queue_result WASM and a DB drain to reach last_error |
| 24 | `config_import_test` | `import_fails_on_schema_mismatch_not_just_malformed_yaml` | unit | S1 | 0.54 | `trovato_kernel::config_storage::yaml::deserialize_entity (private)` | import_config needs a pool, storage and a dir |
| 25 | `config_import_test` | `dry_run_fails_on_the_same_input_a_real_run_fails_on` | unit | S4 | 0.54 | `trovato_kernel::config_storage::yaml::import_config (parse pass, dry_run)` | import_config takes a PgPool and a ConfigStorage with only a Postgres impl |
| 26 | `zz_operator_cli_test` | `mail_limits_merge_keeps_a_hand_written_limit` | unit | S2 | 0.53 | `trovato_kernel::services::mail_worker::blog_mail_limits (key-by-key read)` | tenant.data row written by hand only so the CLI and reader parse it |
| 27 | `zz_operator_cli_test` | `cache_clear_refuses_an_unknown_kind` | unit | ALREADY | 0.46 | `trovato main.rs parse_cache_kind / CacheKind::from_name` | spawns the binary on a migrated scratch DB to read stderr |
| 28 | `config_import_test` | `menu_link_import_fails_when_a_link_is_its_own_parent` | unit | S1 | 0.46 | `trovato_kernel::config_storage::yaml::validate_menu_link_parents (self-parent)` | import_config needs a pool, storage and a dir |
| 29 | `plugin_item_api_test` | `a_background_call_without_the_capability_is_refused` | unit | N:lazy-pool | 0.31 | `trovato_kernel::host::item::register_item_functions (acting_for -> Acting::BackgroundDenied)` | seeds an item and builds RequestServices plus an ItemService over a live pool |
| 30 | `stage_workflow_test` | `an_item_whose_stage_row_is_gone_is_denied` | unit | S2 | 0.28 | `trovato_kernel::access::decide::step_stage (via ItemService::check_access)` | deletes a stage_config row so access_facts finds no stage |
| 31 | `plugin_queue_v2_test` | `worker_reasons_bound_and_clean_text` | unit | ALREADY | 0.28 | `trovato_kernel::cron::worker_failure (1024-byte bound, control chars)` | reason crosses real test_queue_result WASM and a DB drain to reach last_error |
| 32 | `ai_assistant_test` | `history_bounding_drops_old_exchanges_and_says_it_did` | unit | ALREADY | 0.27 | `trovato_kernel::services::ai_assistant::bound_history / build_messages` | reads the wire request off a scripted provider after three real turns |
| 33 | `ai_assistant_test` | `an_unset_temperature_is_left_out_of_the_request` | unit | ALREADY | 0.21 | `trovato_kernel::services::ai_tools::build_openai_body / build_anthropic_body` | sees the body only via the scripted provider recorder |
| 34 | `plugin_test` | `tap_registry_indexes_taps` | unit | S5 | 0.18 | `trovato_kernel::tap::TapRegistry::from_plugins` | compiles trovato_blog wasm to get a LoadedPlugin |
| 35 | `ai_assistant_test` | `a_stored_temperature_still_loads_and_is_sent` | unit | S2 | 0.16 | `AssistantConfig deserialize + ai_tools::build_openai_body` | config row saved to site_config only to be loaded back and sent |
| 36 | `ai_assistant_test` | `a_scope_id_on_a_site_wide_scope_is_a_404` | unit | S1 | 0.16 | `trovato_kernel::routes::assistant::validate_scope_id (String id_kind length rule)` | validator is async, takes AppState, reached via routed GET |
| 37 | `plugin_item_api_test` | `an_unbound_item_service_is_its_own_refusal` | unit | N:lazy-pool | 0.15 | `trovato_kernel::host::item::register_item_functions (save-item via decide_with -> ERR_ITEM_SERVICE_UNAVAILABLE)` | RequestServices::for_background needs a PgPool; probe_pool connects and migrates |
| 38 | `plugin_test` | `tap_registry_handlers_in_weight_order` | unit | S5 | 0.11 | `trovato_kernel::tap::TapRegistry::from_plugins / get_handlers` | compiles trovato_blog wasm to get a LoadedPlugin |
| 39 | `integration_test` | `pathauto_skips_when_alias_exists` | unit | S2 | 0.03 | `trovato_kernel::services::pathauto::auto_alias_item` | alias and pattern rows saved so the function reads them back |
| 40 | `file_storage_conformance_test` | `s3_storage_builds_from_settings_alone` | unit | ALREADY | 0.03 | `S3FileStorage::new / describe / public_url` | none; plain #[test] |
| 41 | `user_without_mail_test` | `find_by_mail_never_matches_an_empty_or_blank_argument` | unit | S1 | 0.01 | `User::find_by_mail (blank-argument guard)` | takes a PgPool; test saves a blank-mail user first |
| 42 | `user_directory_test` | `more_than_the_batch_limit_is_refused` | unit | S1 | 0.01 | `trovato_kernel::host::user::load_users_json` | reached through the test_members WASM route |
| 43 | `user_directory_test` | `find_by_name_prefix_empty_is_refused` | unit | S1 | 0.01 | `trovato_kernel::host::user::find_users_by_name_prefix_json` | reached through the test_members WASM route |
| 44 | `plugin_test` | `tap_registry_empty_when_no_plugins` | unit | ALREADY | 0.01 | `trovato_kernel::tap::TapRegistry::from_plugins` | no fixture; plain #[test] in tests/ |
| 45 | `plugin_test` | `tap_dispatcher_empty_result` | unit | ALREADY | 0.01 | `trovato_kernel::tap::TapDispatcher::dispatch` | no fixture; plain #[test] in tests/ |
| 46 | `plugin_test` | `tap_dispatcher_creation` | unit | ALREADY | 0.01 | `trovato_kernel::tap::TapDispatcher::new` | no fixture; plain #[test] in tests/ |
| 47 | `plugin_test` | `plugin_runtime_has_host_functions` | unit | ALREADY | 0.01 | `trovato_kernel::plugin::PluginRuntime::new / plugin_count` | no fixture; plain #[test] in tests/ |
| 48 | `plugin_test` | `invalid_info_toml_error` | unit | ALREADY | 0.01 | `trovato_kernel::plugin::PluginInfo::parse_str` | temp dir used only to carry TOML to load_plugin |
| 49 | `plugin_test` | `create_runtime_default_config` | unit | ALREADY | 0.01 | `trovato_kernel::plugin::PluginRuntime::new` | no fixture; plain #[test] in tests/ |
| 50 | `plugin_test` | `create_runtime_custom_config` | unit | ALREADY | 0.01 | `trovato_kernel::plugin::PluginRuntime::new` | no fixture; plain #[test] in tests/ |
| 51 | `integration_test` | `e2e_ai_cost_estimate_reflects_pricing_config` | unit | S2 | 0.01 | `trovato_kernel::services::ai_token_budget::AiPricingConfig::cost_for` | pricing saved to site_config only for estimate_cost to read back |
| 52 | `incremental` | `random_updates_decode_equal_to_a_full_build` | unit | ALREADY | 0.00 | `trovato_search_index::update::update_language` | none: no DB; temp dir as a data carrier |
| 53 | `timer_test` | `the_payload_limit_has_a_ceiling` | unit | S1 | 0.00 | `trovato_kernel::timer::set (payload size check against MAX_PAYLOAD_LIMIT)` | TimerService needs a PgPool though the refusal precedes any query |
| 54 | `publishing_options_test` | `the_gates_decide_changes_not_values` | unit | ALREADY | 0.00 | `trovato_kernel::content::ItemService::gate_promotion and gate_authoring` | does not; plain #[test] with no fixture |
| 55 | `plugin_test` | `unknown_tap_rejected` | unit | ALREADY | 0.00 | `trovato_kernel::plugin::PluginInfo::parse_str (validate)` | temp dir used only to carry TOML to load_plugin |
| 56 | `plugin_test` | `request_state_context_store` | unit | ALREADY | 0.00 | `trovato_kernel::tap::RequestState::set_context / get_context` | no fixture; plain #[test] in tests/ |
| 57 | `plugin_test` | `request_state_authenticated_user` | unit | ALREADY | 0.00 | `trovato_kernel::tap::UserContext::authenticated / has_permission` | no fixture; plain #[test] in tests/ |
| 58 | `plugin_test` | `request_state_anonymous_user` | unit | ALREADY | 0.00 | `trovato_kernel::tap::RequestState::default` | no fixture; plain #[test] in tests/ |
| 59 | `plugin_test` | `pending_allowlist_is_empty` | unit | ALREADY | 0.00 | `test-local PENDING_HOST_INTERFACES const` | no fixture; plain #[test] in tests/ |
| 60 | `plugin_test` | `menu_registry_path_matching` | unit | ALREADY | 0.00 | `trovato_kernel::menu::MenuRegistry::match_path` | no fixture; plain #[test] in tests/ |
| 61 | `plugin_test` | `menu_registry_from_json` | unit | ALREADY | 0.00 | `trovato_kernel::menu::MenuRegistry::from_tap_results` | no fixture; plain #[test] in tests/ |
| 62 | `plugin_test` | `host_interface_registrar_map_covers_all_known` | unit | ALREADY | 0.00 | `trovato_kernel::host::HOST_INTERFACE_REGISTRARS vs KNOWN_HOST_INTERFACES` | no fixture; plain #[test] in tests/ |
| 63 | `plugin_test` | `host_functions_register_all` | unit | ALREADY | 0.00 | `trovato_kernel::host::register_all` | no fixture; plain #[test] in tests/ |
| 64 | `plugin_test` | `dependency_resolution_with_deps` | unit | ALREADY | 0.00 | `trovato_kernel::plugin::resolve_load_order` | no fixture; plain #[test] in tests/ |
| 65 | `plugin_test` | `dependency_resolution_no_deps` | unit | ALREADY | 0.00 | `trovato_kernel::plugin::resolve_load_order` | no fixture; plain #[test] in tests/ |
| 66 | `plugin_test` | `dependency_resolution_circular` | unit | ALREADY | 0.00 | `trovato_kernel::plugin::resolve_load_order` | no fixture; plain #[test] in tests/ |
| 67 | `plugin_permissions_test` | `the_shipped_plugins_declarations_all_parse` | unit | ALREADY | 0.00 | `trovato_kernel::plugin::permission_registry::PluginPermissionRegistry::from_tap_results` | does not; plain #[test] with no fixture |
| 68 | `plugin_permissions_test` | `a_redeclared_permission_is_rejected` | unit | ALREADY | 0.00 | `trovato_kernel::plugin::permission_registry::PluginPermissionRegistry::from_tap_results` | does not; plain #[test] with no fixture |
| 69 | `plugin_permissions_test` | `a_plugins_declarations_are_parsed_with_their_owner` | unit | ALREADY | 0.00 | `trovato_kernel::plugin::permission_registry::PluginPermissionRegistry::from_tap_results` | does not; plain #[test] with no fixture |
| 70 | `plugin_permissions_test` | `a_malformed_declaration_is_dropped_and_the_rest_survive` | unit | ALREADY | 0.00 | `trovato_kernel::plugin::permission_registry::PluginPermissionRegistry::from_tap_results` | does not; plain #[test] with no fixture |
| 71 | `plugin_permissions_test` | `a_double_encoded_declaration_still_parses` | unit | ALREADY | 0.00 | `trovato_kernel::plugin::permission_registry::PluginPermissionRegistry::from_tap_results` | does not; plain #[test] with no fixture |
| 72 | `integration_test` | `pathauto_returns_none_without_pattern` | unit | S4 | 0.00 | `trovato_kernel::services::pathauto::auto_alias_item` | pattern lookup reads site_config through PgPool |
| 73 | `integration_test` | `e2e_ai_timeout_config_read_and_resolution` | unit | S2 | 0.00 | `trovato_kernel::services::ai_provider::AiTimeoutConfig::resolve_timeout` | config saved to site_config and read back |
| 74 | `integration_test` | `conference_item_type_exists_with_correct_fields` | unit | S2 | 0.00 | `trovato_sdk::types::FieldType serde (via TestApp::ensure_conference_type)` | reads back the item_type row the fixture seeded |
| 75 | `file_storage_conformance_test` | `startup_check_waits_for_a_slow_directory_but_not_a_slow_bucket` | unit | ALREADY | 0.00 | `trovato_kernel::file::startup_check` | none; plain #[tokio::test] with a fake FileStorage |
| 76 | `field_index_test` | `the_plan_check_finds_reads_of_the_document` | unit | ALREADY | 0.00 | `document_reads (helper in crates/kernel/tests/field_index_test.rs:562)` | none; plain #[test] on in-memory JSON |
| 77 | `client_ip_storage_test` | `the_searched_address_spaces_share_nothing_with_the_stored_ones` | unit | ALREADY | 0.00 | `test-local address space constants (no kernel code)` | none: pure check of the test file constants |
| 78 | `ai_assistant_test` | `the_invalid_scope_is_dropped_and_the_rejection_names_the_reason` | unit | S5 | 0.00 | `trovato_kernel::assistant::registry::AssistantRegistry::from_tap_results (register/validate)` | declaration comes from the real test_assistant_scope plugin at boot |
| 79 | `admin_i18n_test` | `form_builder_words_are_translated_on_admin_forms_and_caught_where_not` | unit | S3 | 0.00 | `trovato_kernel::theme::ThemeEngine::render_form` | marker mode is a process-wide env var read once |
| 80 | `admin_i18n_test` | `data_option_labels_are_printed_as_data_not_translated` | unit | S3 | 0.00 | `trovato_kernel::theme::ThemeEngine::render_form (data_options select)` | marker mode is a process-wide env var read once |

Together: 80 tests, about 29 s over the suite (estimate), about 7 s a shard.
The 20 random targets alone come to 10.55 s; scaled to the 267 targets
outside the top 40 that is about 141 s, or about 159 s for the suite with
the top 40, about 40 s a shard (a rough estimate: most of it is whole
targets that would stop being built).

## Seams worth building

From the table, grouped by the change that would let the tests move. None of
these exists yet.

1. **Relocate, no seam (ALREADY).** 43 tests. 26 of them use nothing at all
   today and move as they are: ten in `plugin_test` (`resolve_load_order`,
   the host interface registrar map, the menu registry, `RequestState`),
   the five `access_decide_test` tests, five
   `plugin_permissions_test` parse tests, `export_stack_test`, the gates
   test in `publishing_options_test`, `file::startup_check`, the plan check
   helper in `field_index_test`, the address constants in
   `client_ip_storage_test` and the search index update property test.
   Outside the sample the census finds 11 targets whose 136 tests are all
   unit (`item_test` 52, `gather_test` 24, `category_test` 13 and 8 more).
   The other 17 reach a public function through the app or the runtime:
   nine in `plugin_test` (`PluginRuntime::new`, `host::register_all`,
   `TapDispatcher`, `PluginInfo::parse_str` through a temporary manifest),
   the three `worker_reasons_*` tests of
   `plugin_queue_v2_test` (`cron::worker_failure`), the AI request body
   tests (`ai_tools::build_openai_body`, `ai_assistant::bound_history`),
   `search::sentiment::parse_label`, `CacheKind::from_name` through the
   operator CLI, `S3FileStorage::new`. No fake, so no contract test.
2. **Validate before the query (S1, N:lazy-pool).** 8 tests. The host
   functions check their arguments, then query: `host::user::load_users_json`
   refuses more than `MAX_LOAD_USERS` ids or a malformed one before its
   `sqlx::query_as` (three `user_directory_test` tests, reached today through
   the `test_members` plugin's route), `host::item` refuses a background call
   without the capability (two `plugin_item_api_test` tests, lazy pool),
   `host::mail::validate`, `timer::set`'s payload ceiling,
   `User::find_by_mail`'s blank argument guard. Extract each check as a
   function of its arguments. No fake, so no contract test; one integration
   test per host function keeps the path through the plugin.
3. **A settings source in front of `site_config` (S2, S4).** 9 tests. The
   AI pricing (`AiPricingConfig::cost_for`) and timeouts
   (`AiTimeoutConfig::resolve_timeout`), the assistant's stored temperature
   and a blank temperature saved from its admin form, the active theme
   (`theme::registry::load_active`), the path alias pattern
   (`services::pathauto::auto_alias_item`, two tests), the queue runner's
   legacy cycle (`cron::load_queue_runner_config`), a blog's mail limits
   (`mail_worker::blog_mail_limits`): each saves a `site_config` (or tenant)
   row only for the function to read it back through
   `models::site_config::SiteConfig::get(pool, key)`. A narrow trait for
   that read, with the Postgres implementation and an in memory one, lets
   each run on a value. **Contract test:** one public function,
   `site_config_contract(store: &dyn ...)`, that sets, reads, overwrites
   and deletes keys and checks tenant fallback, in the shared fixture crate
   (`crates/kernel-test-common/src/site_config_contract.rs`), called from
   one new target, `crates/kernel/tests/site_config_contract_test.rs`, once
   against the in memory store (no database) and once against Postgres, so
   the fake cannot drift. It cannot live under `#[cfg(test)]` in the
   kernel: an integration target links the library built without its test
   items, and the fixture crate links the library, not the kernel's unit
   test build, so a kernel unit test cannot call it either.
4. **Pure passes extracted (S1).** 9 tests. `update_status::fetch_and_store`
   maps a release to a status inside the function that fetches and stores
   it; four `update_status_test` tests start a scratch database and a
   loopback server only to feed it a payload. Extract the mapping. The YAML
   import (`config_storage::yaml`) validates an entity
   (`deserialize_entity`, `validate_menu_link_parents`) inside
   `import_config`, which needs a pool and a `ConfigStorage`; five
   `config_import_test` tests assert only the validation. Extract a parse
   and validate pass. No fake, so no contract test.
5. **A plugin without its WASM (S5).** 3 tests (a fourth is in seam 2).
   `TapRegistry::from_plugins` and `AssistantRegistry::from_tap_results`
   need a `LoadedPlugin`, which today means compiling `trovato_blog` or
   booting with `test_assistant_scope`. A `LoadedPlugin` built from a
   manifest alone would do. No fake of the runtime, so no contract test.
   Worth 0.29 s (estimate): build it only alongside something else.
6. **The clock (S3).** No clock abstraction exists: the kernel reads
   `chrono::Utc::now()` directly at 160 sites in 64 files, and
   `SystemTime::now` or `Instant::now` at 64 more. A few functions already
   take `now` as an argument (`update_status::is_due`,
   `PasswordPolicy::expired`, `routes::admin_timers::relative`,
   `routes::admin_dashboard::errors_at`). In the sample no test was held up
   by the clock; the two S3 tests (`admin_i18n_test`) wait on the
   process-wide translation marker environment variable instead. A clock
   trait is not worth building for these tests.

The other six (`owned_vocabulary::check_item_terms`, the front page teaser,
`import::record::delete_kind`, `access::decide::step_stage`,
`routes::assistant::validate_scope_id`, the conference fixture's own check)
are one-offs, each an S1 or S2 change in its own module.

No storage trait for a whole subsystem (items, users) came up: the sampled
tests that read and write rows assert on the query, and stay up.

## What stays up

815 of the 895 tests read (91%) need what they boot: 402 integration and
413 end to end. They are the suite's point, and should not move:

- **The HTTP surface.** `form_pipeline_test` (all 51: CSRF, saved form
  state, error display), most of `integration_test` (142 of 155), the
  installer and session lockout tests in `zz_operator_cli_test`, the admin
  pages, `access_denied_page_test`, `redirect_query_test`,
  `rate_limit_page_bucket_test`.
- **Access checks that must see the real query.** `gather_permission_test`,
  `field_access_rest_test`, `stage_workflow_test`, `user_role_assignment_test`:
  the filter is in the SQL, and a fake would test the fake.
- **The database itself.** `field_index_test` (query plans), `search_query_test`
  (Postgres text search), `config_storage_test`, `import_test` and
  `import_delete_test`, `translation_write_test`, `sqlx_listener_test`,
  `mail_queue_test`, `zero_downtime_test` (migrations and hand over between
  servers).
- **Redis and timing.** `redis_stuck_test`, `cron_scheduler_test` (the Redis
  lock), `edge_cache_test`, `timer_test`.
- **The WASM host running real plugins.** `plugin_queue_v2_test`,
  `timer_plugin_test`, `background_item_api_test`, `plugin_item_api_test`,
  `plugin_mail_test`, the loop tests of `ai_assistant_test`.
- **Files, S3 and processes.** `file_storage_conformance_test` and
  `file_storage_s3_serving_test`, `zz_file_store_cli_test` and the operator
  CLI (the binary as a process), `performance_test` (query counts per page).
- **Checks of files shipped on disk.** `logout_button_style_test` (a
  stylesheet rule), `plugin_test`'s check of `kernel.wit`, `appearance_test`'s
  renders of the shipped themes, `version_sync`, `plugin_surfaces_test`.
- **The cluster test**, which runs outside the shards, against two kernels.

## Proposed follow on work

Proposals only, in order, each one pull request. Savings are estimates in CI
seconds, from run 47029921885 and the weights file.

1. **Done in B488.** **The kernel binary uses the library.** Make `crates/kernel/src/main.rs`
   call `trovato_kernel` instead of declaring its modules again. Shard 2's
   binary unit step would stop building and running 2,352 duplicate tests.
   At most about 280 s off that step (309 s less its 25.6 s of tests; the
   rest also builds and links the other binaries, which stay), so at most
   about 70 s a shard once the partition spreads it (lower `@shard2`), and
   the same on Coverage shard 2. The first thing that pull request measures
   is the step before and after. A runtime change: anything only the binary uses
   (`parse_cache_kind`) moves into the library or stays in `main.rs`.
2. **Not done (B488): the build saving is gone.** Since B488 a shard's
   kernel targets build as one bundle (`scripts/ci-test-shard.sh`), so a
   target costs about 0.5 s of building, not 3.2 s, and folding these would
   save about 1 s a shard. Still right for the pyramid's own reasons.
   **Fold the unit only targets into `src/`.** The 11 targets the census
   finds with only unit tests (136 tests), and the 26 sampled tests that use
   nothing, as `#[test]`s beside the code they check. About 35 s of binary
   builds (11 times `@per_target` 3.2 s), about 9 s a shard; their own
   time moves with them.
3. **Validate before the query** (seam 2): 8 tests, about 3.7 s.
4. **Extract the pure passes** of `update_status` and the YAML import
   (seam 4): 9 tests, about 6.1 s.
5. **A settings source for `site_config`, with its contract test** (seam 3):
   9 tests, about 3.9 s; worth more as the pattern for new settings than
   for the time.
6. **Move the public function tests** (the 17 ALREADY tests that reach a
   public function through the app or the runtime): about 3.7 s.

Items 3 to 6 together save under a quarter of a minute a shard. The time is
in items 1 and 2, and beyond them in the number of test binaries: 309
integration targets, each built and linked on its own (271 to 383 s of each
shard's first pass in run 47029921885 went to building; shard 4's 383
includes the kernel library).

## Proposed guideline for new tests

Proposed, not yet a rule; it changes nothing in `docs/testing-ci.md`.

1. Decide what the test asserts before choosing where it goes.
2. One function or type, inputs you can build in memory: a `#[test]` in a
   `#[cfg(test)] mod tests` beside the code. This is the default.
3. If the function you need is private or buried in a handler, extract it
   and test it there, rather than reaching it through a `TestApp`.
4. Do not save a row only so a function can read it back; pass the value.
5. Use `crates/*/tests/` and a `TestApp` only when the assertion needs
   Postgres, Redis, files, the WASM host or the HTTP surface.
6. Do not copy the nearest test file's setup; copy its scope only if it is
   yours.
7. `scripts/test-pyramid-report.sh` shows what each test uses.
