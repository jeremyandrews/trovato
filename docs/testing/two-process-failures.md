# Tests that collide two processes at once

The flake gate (`.github/workflows/flake-gate.yml`, `crates/ci-tools/src/flake_gate`)
runs each selected target as two processes at once on one database, one
Redis and one temporary directory, shuffled, 20 times (5 past a sample of
40). It runs one target at a time: the two copies of a target meet each
other, and a target meets what earlier targets left in the database.

BG69's pull request (#652) changed the shared fixture, which selects every
test, and the gate failed twice on the first run of 20:

- run [49439192050](https://github.com/jeremyandrews/trovato/actions/runs/49439192050), head `87d8c2160`: 87 targets;
- run [49457495677](https://github.com/jeremyandrews/trovato/actions/runs/49457495677), head `0c52a6f04`: 91 targets.

Together, 103 targets and 340 tests. This is why each failed, from the two
runs' `flake-gate-logs` artifacts. Every target failed on the first of 20
runs, so a target that is not here may still collide on a later run.

## Classes

| Class | Targets | Shared thing |
| --- | --- | --- |
| [Process-local lock](#process-local-lock) | 52 | network-wide state a file guards with a `static` Mutex or RwLock |
| [Fixed names](#fixed-names) | 18 | a user, type, table, site or id named the same in both copies |
| [Unguarded network-wide state](#unguarded-network-wide-state) | 10 | a setting, plugin row or shared queue changed with no lock at all |
| [State left by another target](#state-left-by-another-target) | 6 | a setting an earlier target's interleaved save and restore left behind |
| [Pattern cleanup or count](#pattern-cleanup-or-count) | 4 | rows deleted or counted by a `LIKE` pattern both copies match |
| [Connections run out](#connections-run-out) | 3 | a `TestApp` or pool per test: `PoolTimedOut` |
| [Counts disturbed](#counts-disturbed) | 3 | a statement, plan or cache generation count the other copy moves |
| [Whole-network page size](#whole-network-page-size) | 3 | the permission grid, which lists every role, past a 4 MiB read cap |
| [Shared rate-limit bucket](#shared-rate-limit-bucket) | 2 | a rate-limit key both copies fill |
| [Fixed Redis database](#fixed-redis-database) | 1 | `performance_test`'s Redis database 13 |
| [Not a collision](#not-a-collision) | 1 | `tokenizer_parity` fails the same way in both lanes |

The counts are of the two first runs. BG106b added 51 rows for targets it
changed for the same reasons; each class section gives the new total.
BG106e found one more class, outside those runs:
[lock order across sites](#lock-order-across-sites).

## The gate on this pull request

With the process-local lock class fixed, the gate on this pull request
(run [49517786572](https://github.com/jeremyandrews/trovato/actions/runs/49517786572),
head `9deca135f`) failed 37 targets on its first run, down from 103. 32 are
in the classes below that this pull request does not fix, and
`tokenizer_parity` is not a collision. The other four:

- `integration_test`: its registration tests, which took the
  `user_registration` lock, found registration already closed in both
  copies. They set only the legacy `allow_user_registration` boolean, and a
  stored `user_registration` mode wins over it: a mode left by targets that
  write it with no cross-process lock (`access_rules_test`,
  `rate_limit_roles_test`, and `registration_mode_test` and
  `external_login_test`, whose locks are process-local) decided. The tests
  now take the lock alone, store the mode they need, and put both settings
  back. The writers are still
  [state left by another target](#state-left-by-another-target) for any
  other reader of the setting; taking the same `user_registration`
  `SiteLock` would fix them.
- `webauthn_management_test`, new here: fixed names, the fixed users
  `fresh_user` clears of credentials, as in `webauthn_authentication_test`.
- `cache_metrics_test`, new here: counts disturbed, a warm item load
  counted no cache hit because the other copy's writes moved the item cache.
- `bulk_action_test`, new here: the content listing came back without its
  bulk form for `items_the_user_may_not_edit_are_counted_failed`; BG106b
  diagnosed it as whole-network page size (see its row).

## Every target

| Target | Failing tests | Cause | Fix |
| --- | --- | --- | --- |
| `access_agreement_test` | `every_sql_visibility_predicate_agrees_with_the_access_rule` | counts disturbed: lists every item in the network a viewer may see; the other copy's rows change the list | fixed: `SiteLock("access_agreement_every_item")` around the test (two at once: 2 of 2 processes pass in the full local pass) |
| `access_denied_page_test` | `closed_registration_is_access_denied_not_missing` | unguarded network-wide state: `user_registration` / `allow_user_registration` saved and restored with no lock | fixed: `common::USER_REGISTRATION` around the save and restore (two at once: 2 of 2 processes pass in the full local pass) |
| `access_rules_test` | `registration_is_refused_by_each_rule_type` | unguarded network-wide state: `user_registration` / `allow_user_registration` saved and restored with no lock | fixed: `SiteLock("user_registration")` in `open_registration`, around the save and restore (two at once: 2 of 2 processes pass in the full local pass) |
| `account_created_security_test` | (whole file) | process-local lock: the registration mode under `REGISTRATION` | fixed: `open_registration` takes `common::USER_REGISTRATION` in place of the mutex (two at once: 2 of 2 processes pass in the full local pass) |
| `account_functions_test` | (whole file) | unguarded network-wide state: the registration mode saved and restored by `set_registration` with no lock | fixed: `set_registration` takes `common::USER_REGISTRATION` (two at once: 2 of 2 processes pass in the full local pass) |
| `admin_anatomy_test` | `every_kind_of_admin_page_has_the_shell_anatomy`, `preferences_set_the_theme_and_the_admin_language_and_direction`, `the_sidebar_opens_where_you_are_and_remembers_groups_opened_by_hand` | pattern cleanup or count: `forget` deletes `users WHERE name LIKE '{prefix}-%'`: the other copy's admin (401) | fixed: each account deleted by its exact name or id through `defer_cleanup`; no `LIKE` sweep (two at once: 2 of 2 processes pass in the full local pass) |
| `admin_config_robots_test` | (whole file) | unguarded network-wide state: the site form posts back the registration mode other tests write | fixed: `base_pairs` takes `common::USER_REGISTRATION` (two at once: 2 of 2 processes pass in the full local pass) |
| `admin_forms_test` | (whole file) | pattern cleanup or count: `admin` deleted `users WHERE name LIKE '{prefix}-%'`, the other copy's admin too | fixed: the admin deleted by its exact name; bodies read under `common::GRID_BODY_CAP` (two at once: 2 of 2 processes pass in the full local pass) |
| `admin_lists_scan_test` | (whole file) | pattern cleanup or count: the admin deleted and its owner id found by `LIKE '{prefix}-%'`; fixed names: menus `2` and `2 B246 Menu` | fixed: the admin deleted and found by its exact name (`admin_named`, `common::user_id_of`); `SiteLock("menu_b246_key")` around the menu test (two at once: 2 of 2 processes pass in the full local pass) |
| `admin_lists_test` | `a_bulk_delete_names_how_many_items`, `the_content_listing_filters_sorts_and_counts`, `the_content_listings_filter_through_pipeline_get_forms` | pattern cleanup or count: cleanup deletes `users WHERE name LIKE '{prefix}-%'`: the other copy's admin (401, 403) | fixed: the admin deleted by its exact name (`admin_named`) (two at once: 2 of 2 processes pass in the full local pass) |
| `admin_media_config_test` | `the_page_saves_and_shows_the_metadata_choice` | unguarded network-wide state: `file_metadata_policy` keys saved and restored with no lock | fixed: `SiteLock("file_metadata_policy")` around the test (two at once: 2 of 2 processes pass in the full local pass) |
| `admin_permission_gates_test` | (whole file) | whole-network page size: bodies, the permission grid among them, read under a 4 MiB cap | fixed: bodies read under `common::GRID_BODY_CAP` (two at once: 2 of 2 processes pass in the full local pass) |
| `admin_queue_dlq_test` | (three tests) | fixed names: accounts `dlq_*_admin` | fixed: accounts from `common::owned_login` (two at once, 20 runs: 40 of 40 processes pass) |
| `admin_record_view_test` | `view_route_still_requires_an_admin` | fixed names: accounts `recviewadmin1`..`5` and `recviewreader` both copies insert (`idx_users_mail_unique`); the reference plugin's status row and tables | fixed: accounts from `common::owned_login`; the plugin's status row and table creation under `SiteLock("plugin:trovato_record_ref")` (two at once, 20 runs: 40 of 40 processes pass) |
| `admin_timers_test` | `the_throttles_form_saves_validates_and_logs`, `the_throttles_form_refuses_a_payload_limit_past_the_ceiling` | unguarded network-wide state: the timer throttles, saved and restored with no lock | fixed: `SiteLock("timer_settings")` around both tests (two at once: 2 of 2 processes pass in the full local pass) |
| `ai_assistant_test` | `a_bad_call_becomes_a_failed_result_and_the_loop_carries_on`, `a_copied_proposal_stays_decided_for_the_previous_release`, `a_high_risk_proposal_needs_the_confirmation`, `a_provider_refusal_is_logged_with_its_status_and_body`, `a_read_only_conversation_refuses_a_message`, `a_read_tool_runs_and_its_result_reaches_the_next_request`, `a_reader_granted_all_three_permissions_gets_in`, `a_sensitive_argument_never_reaches_the_tool_record`, `a_stored_temperature_still_loads_and_is_sent`, `a_text_only_turn_lands_in_the_transcript_and_the_usage_log`, `a_write_tool_proposes_and_changes_nothing`, `an_administrator_alone_passes_the_plugins_own_check`, `an_owner_who_lost_the_scope_cannot_apply_from_anywhere`, `an_unset_temperature_is_left_out_of_the_request`, `applying_a_proposal_is_what_makes_the_change`, `done_reports_the_usage_the_conversation_records`, `every_post_returns_a_fresh_token_that_the_next_post_can_use`, `history_bounding_drops_old_exchanges_and_says_it_did`, `somebody_elses_proposal_is_a_404`, `starting_over_closes_the_old_conversation_and_takes_a_fresh_snapshot`, `the_conversation_reads_back_as_json_for_its_owner_only`, `the_launcher_appears_on_an_item_of_a_named_type_and_nowhere_else`, `the_message_and_token_caps_each_make_the_page_read_only`, `the_no_javascript_paths_redirect_and_discard_executes_nothing`, `the_rate_limit_refuses_a_second_message_in_the_hour`, `the_site_guidance_follows_the_scope_and_the_admin_language`, `the_tool_call_limit_stops_the_loop_and_says_so` | process-local lock: `ai_providers`, `ai_defaults`, `ai_assistant_config`, `ai_token_budgets` under `SITE_LOCK` | fixed: 40 of 40 processes pass; sign-in accounts from `common::owned_login` (a name per call, removed by `defer_cleanup`), which a fresh database otherwise saw both copies insert at once |
| `ai_cost_pricing_test` | `an_aliased_model_is_priced_from_the_model_that_was_requested`, `unpriced_calls_do_not_read_as_zero_spend` | unguarded network-wide state: `ai_providers`, `ai_defaults`, `ai_switch` with no lock | fixed: `SiteLock("ai_settings")`, the name every AI writer takes (two at once: 2 of 2 processes pass in the full local pass) |
| `ai_provider_test_connection_test` | `a_urlencoded_post_the_fixed_script_now_sends_reaches_the_handler`, `a_multipart_post_the_old_script_sent_still_gets_the_json_failure_shape`, `a_second_post_with_the_token_the_first_answer_returned_reaches_the_handler` | unguarded network-wide state: `ai_providers`, `ai_defaults`, `ai_switch` with no lock | fixed: `SiteLock("ai_settings")` (two at once: 2 of 2 processes pass in the full local pass) |
| `ai_send_path_test` | `a_failed_stream_start_shows_a_generic_message`, `chat_route_refuses_and_health_reports_ai_state`, `switches_refuse_plugin_ai_and_preserve_unrelated_http` | process-local lock: `ai_providers`, `ai_defaults`, `ai_switch` under `SERIAL` | fixed: 40 of 40 processes pass |
| `ai_switch_admin_test` | `a_missing_csrf_token_is_refused`, `a_user_without_the_permission_gets_403`, `an_admin_toggles_each_feature`, `an_admin_turns_all_ai_off_with_a_reason_and_back_on`, `an_unreadable_setting_shows_no_switch`, `every_admin_page_carries_the_banner_while_anything_is_off`, `the_assist_buttons_are_absent_while_generation_is_off`, `the_page_lists_the_ten_newest_changes` | process-local lock: the `ai_switch` row and the `system_log` change list under `SERIAL` | fixed: 40 of 40 processes pass |
| `ai_switch_operator_test` | `with_the_environment_off_the_page_shows_the_operator_message_and_refuses_changes` | unguarded network-wide state: `ai_providers`, `ai_defaults`, `ai_switch` with no lock | fixed: `SiteLock("ai_settings")` (two at once: 2 of 2 processes pass in the full local pass) |
| `ai_usage_budget_test` | `anonymous_search_is_held_to_a_site_level_cap`, `one_call_on_each_path_records_its_real_usage` | process-local lock: `ai_providers`, `ai_token_budgets`, and an `ai_switch` left off by an AI target's interleaved restore | fixed: 40 of 40 processes pass |
| `alias_resolution_test` | `another_languages_alias_redirects_to_the_pages_own` | unguarded network-wide state: the Spanish `language` row, added and removed with no lock | fixed: `SiteLock("language_es")` in `ensure_spanish` (two at once: 2 of 2 processes pass in the full local pass) |
| `api_ai_assist_test` | (four tests) | fixed names: accounts `ai_assist_*` and their rate-limit addresses | fixed: accounts from `common::owned_login`, addresses from the owned names (two at once, 20 runs: 40 of 40 processes pass) |
| `appearance_test` | `a_theme_save_stores_both_keys_together` | process-local lock: the stock and admin theme keys under `THEMES` | fixed: 40 of 40 processes pass |
| `audit_trail_test` | `menu_link_writes_are_audited` | fixed names: menu link path `/b88b` in both copies (duplicate key on `uq_menu_link_tenant_path_menu_stage`) | fixed: the path from `unique("b88b")` (two at once, 20 runs: 40 of 40 processes pass) |
| `bulk_action_test` | `items_the_user_may_not_edit_are_counted_failed`, `a_large_publish_runs_in_three_chunks_and_reports`, `a_cancelled_batch_stops_after_its_current_chunk`, `losing_the_permission_mid_run_fails_the_batch` | whole-network page size: the content listing's first page, filled by the other copy's and other targets' items, held no row the author may open, so no bulk form | fixed: `bulk` reads `/admin/content?q=` narrowed to a published anchor item of its own, removed by `defer_cleanup` (two at once: 2 of 2 processes pass in the full local pass) |
| `cache_metrics_test` | `loading_an_item_twice_counts_a_miss_then_a_hit` | counts disturbed: the item cache generation the other copy's writes move | fixed: `SiteLock("cache_generation:items")` around the test (two at once: 2 of 2 processes pass in the full local pass) |
| `category_reference_test` | `the_field_screen_requires_an_existing_category` | fixed names: fixed type `b72_tag_field_admin` and user `b72tagfield` | fixed: type name from a UUIDv7's random tail and admins from `common::username`, removed on exit; shared categories and tags seeded so the other copy's insert is found, not fatal (two at once: 2 of 2 processes pass in the full local pass) |
| `client_ip_storage_test` | `the_deletion_step_up_limit_cannot_be_dodged_with_forwarded_for` | shared rate-limit bucket: the `password` rate limit bucket of peer `127.0.0.1` | fixed: `SiteLock("rate_limit_peer_127.0.0.1")` around the two tests that fill the loopback peer's bucket (two at once, 20 runs: 40 of 40 processes pass) |
| `comment_mail_test` | `the_author_notice_follows_the_site_setting_on_both_paths` | process-local lock: `comment_notify_authors` under `NOTICES` | fixed: 40 of 40 processes pass |
| `comment_moderation_test` | `a_comment_marked_spam_is_retained_and_invisible`, `a_held_comment_is_not_readable_by_id`, `an_unrecognised_default_fails_closed_into_the_queue` | process-local lock: `comment_default_status` under `DEFAULT_STATUS` | fixed: 40 of 40 processes pass |
| `comment_trust_ladder_test` | `a_new_account_waits_for_review`, `a_zero_threshold_disables_the_ladder`, `the_ladder_does_not_hold_comments_on_an_open_site` | process-local lock: `comment_default_status`, `comment_trust_threshold` under `SETTINGS` | fixed: 40 of 40 processes pass |
| `config_admin_coverage_test` | `ai_crawler_and_robots_txt_custom_keys_round_trip_through_the_site_form` | unguarded network-wide state: the site form posts back the registration mode | fixed: `common::USER_REGISTRATION` beside its robots lock (two at once: 2 of 2 processes pass in the full local pass) |
| `config_storage_test` | `config_export_carries_tag_slug`, `config_round_trip_keeps_link_list_telephone_settings_and_allowed_values` | fixed names: names cut to the first 8 hex digits of a UUIDv7, which are its timestamp | fixed: names from the UUIDv7's random tail (`[24..]`), the tag slug from the whole UUID (two at once: 2 of 2 processes pass in the full local pass) |
| `contact_form_test` | `the_form_tells_a_public_visitor_only_when_the_site_cannot_send_mail` | unguarded network-wide state: the contact plugin's `plugin_status` row switched off by `zz_leaves_the_plugin_disabled` while the other copy builds its app | fixed: `site_mail` and the grants under `SiteLock("site_mail")` and `SiteLock("contact_form_grants")`; the plugin's status row under `SiteLock("plugin:trovato_contact")`, held alone by each app build and by `zz_leaves_the_plugin_disabled`; each send empties the plugin's `mail` bucket first, in its `site_mail` turn (two at once, 20 runs: 40 of 40 processes pass) |
| `content_type_duplicate_field_test` | `the_form_refuses_a_field_name_the_type_already_has`, `the_ajax_path_refuses_a_field_name_the_type_already_has`, `adding_a_field_keeps_the_types_other_settings_keys`, `an_unknown_field_type_is_refused_rather_than_silently_text`, `the_migration_drops_duplicate_field_definitions_and_is_idempotent` | fixed names: fixed scratch types, seeded and deleted by both copies | fixed: a `SiteLock("dup_field:<test>")` per test; sign-in accounts from `common::owned_login` (a name per call, removed by `defer_cleanup`), which a fresh database otherwise saw both copies insert at once (two at once, 20 runs: 40 of 40 processes pass) |
| `content_type_edit_keeps_fields_test` | `a_field_edit_after_a_type_edit_keeps_both_fields`, `b83c_the_content_type_form_is_a_pipeline_form`, `b83c_the_field_list_and_field_forms_are_pipeline_forms`, `b83c_the_search_settings_forms_are_pipeline_forms`, `the_add_form_refuses_a_machine_name_only_the_database_knows`, `the_edit_form_keeps_the_types_fields_and_other_settings` | fixed names: fixed types `keep_fields_*` and fixed admin addresses | fixed: a `SiteLock("keep_fields:<test>")` per test around its fixed type; sign-in accounts from `common::owned_login` (a name per call, removed by `defer_cleanup`), which a fresh database otherwise saw both copies insert at once (two at once, 20 runs: 40 of 40 processes pass) |
| `content_type_field_shape_test` | `plugin_registration_keeps_admin_settings_and_fields_across_boots` | process-local lock: a field added to the shared `site` type under `SITE` | fixed: 40 of 40 processes pass; BG106b also: the shape test reads its two fields among others on the shared `blog` row, and the legacy row is named per run; sign-in accounts from `common::owned_login` (a name per call, removed by `defer_cleanup`), which a fresh database otherwise saw both copies insert at once (two at once, 20 runs: 40 of 40 processes pass) |
| `cron_scheduler_test` | `an_external_call_during_a_scheduled_run_is_skipped`, `shutdown_during_a_settings_read_starts_no_run` | process-local lock: Redis `cron:lock` and `cron_interval_secs` under the file's cron mutex | fixed: 40 of 40 processes pass |
| `cron_stuck_task_test` | `a_stuck_task_is_timed_out_and_the_next_run_proceeds` | process-local lock: Redis `cron:lock`, deleted by `clear_lock`, under `CRON_LOCK` | fixed: 40 of 40 processes pass |
| `doc_convert_plugin_test` | `the_real_queue_worker_converts_only_with_item_background` | process-local lock: the fixture's `plugin_queue` rows and `queue_result` key under `SERIAL` | fixed: 40 of 40 processes pass |
| `doc_ingest_test` | `an_insert_queues_one_job_and_an_unmapped_type_queues_none`, `replacing_the_file_queues_again_and_the_old_job_is_skipped`, `the_admin_page_is_gated_and_lists_add_and_removes_mappings` | process-local lock: `plugin_queue` jobs and `doc_ingest_status` rows under `SERIAL` | fixed: 40 of 40 processes pass |
| `edge_cache_test` | `a_configured_tag_header_name_is_comma_separated`, `a_drain_whose_caller_stops_waiting_still_dispatches_what_it_took`, `a_gather_listing_carries_the_items_tag`, `a_purge_the_plugin_failed_is_sent_again_by_the_next_drain`, `a_route_that_sets_its_own_cache_control_is_left_alone`, `a_search_page_carries_the_items_tag_even_with_no_results`, `a_signed_in_session_cookie_is_always_private_no_store`, `an_anonymous_item_page_is_public_with_site_and_item_tags`, `an_authorization_header_is_always_private_no_store`, `an_unprefixed_page_on_a_multi_language_site_is_never_public_but_its_prefixed_address_is`, `plugin_http_to_an_unallowed_loopback_address_is_still_refused`, `the_admin_everything_purge_dispatches_all_true_through_a_real_plugin`, `the_admin_purge_form_validates_and_takes_both_scopes`, `the_stock_front_page_carries_the_items_tag`, `trovato_cdn_purge_http_delivers_item_tile_and_everything_purges`, `with_settings_unset_the_anonymous_page_carries_no_public_and_the_signed_in_one_is_private` | connections run out: a `TestApp` per test and seed pools: connections run out (PoolTimedOut) | fixed: `build_app` closes each app's pool when the test ends; `TEST_SERIAL` is `SiteLock("edge_cache_purge")`; the prefix test takes `SiteLock("language_prefix_default")` (two at once: 2 of 2 processes pass in the full local pass) |
| `error_page_test` | `a_browser_gets_one_themed_page_for_every_error`, `nobody_signed_in_is_shown_access_denied_with_the_login_form` | state left by another target: `language_prefix_default` left on by an earlier target (`/en/` home link) | fixed by the writers: `language_admin_test` and `edge_cache_test` take `SiteLock("language_prefix_default")`, and `TestApp` builds its state holding it shared; no change here (two at once: 2 of 2 processes pass in the full local pass) |
| `external_login_test` | `oidc_callback_matches_verified_email_and_rotates_the_login_session` | process-local lock: the registration mode under `REGISTRATION` | fixed: `SiteLock("user_registration")` (two at once: 2 of 2 processes pass in the full local pass) |
| `field_access_group_roles_test` | `a_write_is_gated_by_the_tier_of_the_items_own_group`, `one_viewer_holds_a_different_tier_on_each_group` | process-local lock: `plugin.trovato_field_access_ref.field_rules` under `RULES` | fixed: 40 of 40 processes pass |
| `field_access_write_test` | `a_denied_field_is_in_neither_the_revision_preview_nor_the_compare`, `creating_an_item_with_a_denied_field_is_refused`, `editing_a_denied_field_is_refused_and_the_stored_value_survives`, `the_edit_form_shows_neither_the_input_nor_the_value` | unguarded network-wide state: `trovato_field_access_ref`'s `plugin_status` row switched off after every test | fixed: the plugin's status row under `SiteLock("plugin:trovato_field_access_ref")`, alone for the build, shared for each switch-off (two at once, 20 runs: 40 of 40 processes pass) |
| `field_constraints_test` | `an_update_is_judged_again_against_the_locked_row` | counts disturbed (BG106c): the item cache generation; the other copy's item writes bump it, which clears this process's item cache between the test's two reads, so the stale copy it needs is gone ("the premise: the cache was not told", lane B) | fixed: the test reads and updates through an `ItemService` of the app's parts with a cache of its own, which no generation watcher clears (a `SiteLock("cache_generation:items")` around the file was tried first and failed the gate once in 20: a bump sent before the lock changed hands still reached this process's watcher after it) |
| `file_scan_slot_test` | (whole file; full selection runs [50500229207](https://github.com/jeremyandrews/trovato/actions/runs/50500229207) and [50578193883](https://github.com/jeremyandrews/trovato/actions/runs/50578193883), run 1, both lanes) | connections run out (B575ag): a `TestApp` per test, pool of 4, never closed, 13 a process beside the shared app's 25, in both copies, past the server's 100 connections; the next test's seed pool, `AppState` plugin install or `SiteConfig::set` timed out (`PoolTimedOut`). Behind it, a process-local lock: the scripted providers' variables and `plugin_status` rows under the file's `TURN` mutex | fixed: `site` closes each app's pool when the test ends; `TURN` is `SiteLock("plugin:test_file_scan")` (two at once, 20 runs: 40 of 40 processes pass) |
| `form_pipeline_test` | `a_non_admin_editor_adds_another_value`, `b83c_the_pathauto_patterns_form_is_a_pipeline_form`, `b83c_the_site_search_forms_are_get_pipeline_forms` | state left by another target: `language_prefix_default` left on; fixture plugins switched off by `restore_plugins` | fixed: `language_prefix_default` by the writers and the fixture; refusals and submit counts under `SiteLock("form_pipeline_refusals")`; the fixture plugins' status rows under `SiteLock("plugin:form_pipeline_fixtures")`, alone for the build, shared for each switch-off (two at once, 20 runs: 40 of 40 processes pass) |
| `front_page_test` | `a_promoted_teaser_links_its_alias_with_the_language_prefix`, `a_translated_front_page_offers_its_translations`, `front_page_set_to_a_plugin_route_renders_it`, `promoted_item_behind_newer_published_items_is_listed`, `the_admin_form_saves_only_a_path_that_resolves` | process-local lock: `site_front_page` under `FRONT_PAGE` | fixed: 40 of 40 processes pass; BG106b also: the site form post holds `SiteLock("user_registration")` and the `llms.txt` test `SiteLock("llms_txt")` (two at once: 2 of 2 processes pass in the full local pass) |
| `gather_access_test` | `whole_fields_projection_drops_denied_fields` | unguarded network-wide state: the field access plugin's `plugin_status` row restored or deleted while the other copy builds its app | fixed: the save, enable, boot and restore of the plugin's status row as one `SiteLock("plugin:trovato_field_access_ref")` turn (two at once, 20 runs: 40 of 40 processes pass) |
| `gather_ranked_provider_test` | (the editor's test) | fixed names: account `ranked_editor` | fixed: account from `common::owned_login` (two at once, 20 runs: 40 of 40 processes pass) |
| `gather_relationship_bench_test` | `relationship_gathers_meet_their_budgets` (ignored benchmark) | counts disturbed: the same seed and plans as `gather_relationship_plan_test` | fixed: `SiteLock("gather_relationship_seed:relationship_gathers_meet_their_budgets")` (two at once: 2 of 2 processes pass in the full local pass) |
| `gather_relationship_plan_test` | `relationship_gathers_keep_their_indexes` | counts disturbed: the other copy's 100k row seed transaction holds the xmin horizon; the plan changes | fixed: `SiteLock("gather_relationship_seed:relationship_gathers_keep_their_indexes")` around the seed and the plans (two at once: 2 of 2 processes pass in the full local pass) |
| `gather_relationship_sql_test` | `related_table_filters_and_sorts_return_the_right_rows` | fixed names: fixed tables `test_follow`, `test_bookmark` and type `gather_relsql_test` | fixed: `SiteLock("gather_relationship_sql_tables")` around the test, and a `defer_cleanup` that drops the tables and the type (two at once: 2 of 2 processes pass in the full local pass) |
| `gather_semantic_test` | `embedding_search_feeds_gather_when_pgvector_available` | fixed names: the same conference item and model `pf4-test-model`; each deletes the other's embedding | fixed: an embedding model name of its own per call, removed by item and model with `defer_cleanup` (two at once, 20 runs: 40 of 40 processes pass); BG106c: `semantic_relevance_order_default_and_sort_override` ranked by the fixed model `pf41-relevance-model`, so each copy read the other's three embeddings too; it now takes a model of its own from `common::owned_name`. Its neighbours `embedding_search_feeds_gather_when_pgvector_available` and `id_in_rewrite_selects_only_listed_items` took the first conference items by title, which can be the other copy's items as it deletes them ("stored embedding should be found", "exactly the two listed ids should match"); all three now create their conference items with `own_conference`, removed by `defer_cleanup` |
| `gather_tile_test` | `a_gather_tile_costs_the_same_queries_for_one_row_as_for_six` | process-local lock: query counts under the in-process `COUNTS` lock | fixed: 40 of 40 processes pass |
| `geo_slot_test` | `a_provider_is_never_called_faster_than_its_interval`, `failure_answers_are_not_cached`, `the_nominatim_plugin_meets_the_geocode_contract` | process-local lock: Nominatim `base_url` and `contact_email` under `NOMINATIM_TURN` | fixed: 40 of 40 processes pass |
| `group_conversation_bench_test` | `a_million_conversations` (ignored benchmark) | fixed names: the conversation seed `group_conversation_plan_test` also uses | fixed: `SiteLock("conversation_seed:a_million_conversations")` (two at once: 2 of 2 processes pass in the full local pass) |
| `group_conversation_plan_test` | `the_inbox_and_the_thread_read_through_indexes` | fixed names: fixed table `b298d_seed_plan` and fixed user ids | fixed: `SiteLock("conversation_seed:the_inbox_and_the_thread_read_through_indexes")` around the seed and the plans (two at once: 2 of 2 processes pass in the full local pass) |
| `group_test` | `fifty_grouped_items_cost_the_same_queries_as_fifty_ungrouped` | counts disturbed: cache generations bumped by the other copy between the warm render and the counted one | fixed: the counting test holds `SiteLock("group_test_counts")` alone and every other test of the file holds it shared, so no group type or item is saved between the warm and the counted gather (two at once, 20 runs: 40 of 40 processes pass) |
| `group_ui_test` | (whole file) | unguarded network-wide state: `trovato_groups`' `plugin_status` row read, changed and put back; interleaved, it is left enabled | fixed: `world` takes `SiteLock("plugin_trovato_groups")`, the name `plugin_api_test` takes (two at once: 2 of 2 processes pass in the full local pass) |
| `image_metadata_test` | `storing_the_same_id_twice_writes_nothing_the_second_time` | unguarded network-wide state: `file_metadata_policy`, read without the file's (in-process) policy lock | fixed: the process-local `policy_lock` replaced by `SiteLock("file_metadata_policy")`, as `admin_media_config_test` takes it (two at once, 20 runs: 40 of 40 processes pass) |
| `integration_test` | `e2e_ai_chat_rate_limit_returns_429`, `json_registration_creates_inactive_user`, `json_registration_returns_404_when_disabled`, `registration_form_returns_403_when_disabled` | process-local lock: `allow_user_registration` under `REGISTRATION_LOCK`, `ai_chat` under `AI_CHAT_LOCK` | locks fixed: 40 of 40 processes pass the locked tests; fixed: every writer of the registration mode takes `SiteLock("user_registration")` (`common::USER_REGISTRATION`), `e2e_admin_list_users` signs in as an account of its own, found by `?q=` and removed by `defer_cleanup`, and the stage search suffixes use the UUID's random tail; sign-in accounts from `common::owned_login` (a name per call, removed by `defer_cleanup`), which a fresh database otherwise saw both copies insert at once (two at once, 20 runs: 40 of 40 processes pass) |
| `item_form_roundtrip_test` | `a_record_reference_survives_an_edit` | fixed names: the created item found by the fixed title `Refers` | fixed: the item titled `Refers-<target>` and found by that title; sign-in accounts from `common::owned_login` (a name per call, removed by `defer_cleanup`), which a fresh database otherwise saw both copies insert at once; the JSON create titles from `common::owned_name` (two at once, 20 runs: 40 of 40 processes pass) |
| `item_kinds_listing_test` | `a_kind_registered_as_one_row_works_with_no_code_change`, `a_feed_of_a_default_gather_lists_content_only` | fixed names: new from main; both copies insert `item_kind` code 900, which the assertion names, while the other copy's gathers resolve kinds | fixed: `SiteLock("item_kind_registry")`, alone for the test that registers the kind, shared for the rest of the file (two at once, 20 runs: 40 of 40 processes pass) |
| `item_preview_test` | `a_preview_renders_the_submission_and_saves_nothing`, `a_disabled_preview_offers_no_button`, `a_required_preview_withholds_save_until_previewed`, `the_type_form_sets_the_preview_mode` | fixed names: types `b158_preview_*` | fixed: `SiteLock("item_types:b158_preview")` around each test (two at once: 2 of 2 processes pass in the full local pass) |
| `item_render_parity_test` | `every_seeded_item_renders_as_its_snapshot` | fixed names: fixed item ids, types and admin, deleted by type | fixed: `common::hold_across_processes(.., "item_render_parity_rows")` around both snapshot tests (from main); a `SiteLock` of the same name added beside it waited on its own advisory lock and hung both copies, and was removed (two at once, 20 runs: 40 of 40 processes pass) |
| `item_save_landing_test` | `a_save_never_lands_on_another_site`, `an_alias_given_on_the_add_form_is_where_the_item_lives`, `the_admin_forms_land_on_the_item`, `the_item_forms_land_on_the_item_with_a_message` | state left by another target: `language_prefix_default` left on by an earlier target (`/en/` redirects) | fixed by the writers: `language_admin_test` and `edge_cache_test` take `SiteLock("language_prefix_default")`, and `TestApp` builds its state holding it shared; no change here (two at once: 2 of 2 processes pass in the full local pass) |
| `item_view_access_test` | `the_promoted_listing_asks_for_access_content` | process-local lock: `access content` on the built-in anonymous role under `SERIAL` | fixed: 40 of 40 processes pass |
| `item_write_paths_test` | `deleting_an_item_removes_its_aliases_and_menu_links` | fixed names: a menu named from the UUIDv7's first 12 hex digits, its timestamp | fixed: the menu named from the random tail (`[20..]`) (two at once: 2 of 2 processes pass in the full local pass) |
| `language_admin_test` | `the_default_language_prefix_redirects_or_serves` | unguarded network-wide state: `language_prefix_default` saved and deleted with no lock | fixed: `SiteLock("language_prefix_default")` around the test, and the app reloads its languages after taking it (two at once: 2 of 2 processes pass in the full local pass) |
| `lens_config_test` | `a_file_two_lenses_down_is_drawn`, `a_search_result_lens_draws_the_fields_it_names`, `a_stored_lens_that_no_longer_parses_is_disabled_and_the_default_draws`, `the_item_page_draws_its_dates_its_terms_and_a_target_s_dates` | fixed names: fixed types `lens_cfg_*` | fixed: a `SiteLock("lens_config_test:<test>")` per test around its fixed types (two at once: 2 of 2 processes pass in the full local pass) |
| `link_list_telephone_fields_test` | (the admin field screens) | fixed names: accounts `b302adminfield`, `b302adminlink`, `b302relabel` and their rate-limit address | fixed: accounts from `common::owned_login`, address from the owned name (two at once, 20 runs: 40 of 40 processes pass) |
| `listing_settings_test` | `item_views_are_counted_and_shown_to_the_permission` | process-local lock: `count_content_views` under `SERIAL` | fixed: 40 of 40 processes pass |
| `llms_txt_test` | (whole file) | unguarded network-wide state: `llms_txt`, and type `b598_llms_test` removed when one process's last test ends | fixed: `SiteLock("llms_txt")` around the writers and `SiteLock("llms_txt_item_type")` in `ensure_item_type` (two at once: 2 of 2 processes pass in the full local pass) |
| `mail_slot_test` | `a_bulk_chain_with_no_provider_holds_bulk_mail_and_does_not_borrow_the_main_chain`, `a_bulk_only_plugin_setting_still_delivers_bulk_mail`, `a_chain_falls_over_only_when_the_first_provider_is_certain_it_refused`, `a_postmark_transport_failure_is_retried_from_the_top_not_sent_through_smtp`, `the_bulk_setting_routes_bulk_mail_and_unset_follows_the_main_chain`, `the_postmark_plugin_meets_the_mail_transport_contract` | process-local lock: Postmark `api_url` and `server_token`, and the outbox drain, under `POSTMARK_TURN` | fixed: 40 of 40 processes pass |
| `maintenance_mode_test` | `maintenance_mode_turns_the_site_away_except_for_admins_and_sign_in` | unguarded network-wide state: maintenance mode, which answers every page 503 | fixed: `SiteLock("maintenance_mode")`, which `page_cache_test` also takes (two at once: 2 of 2 processes pass in the full local pass) |
| `mcp_switch_test` | `the_site_setting_and_the_ai_switch_each_turn_the_endpoint_off` | unguarded network-wide state: `ai_switch` and the AI rows with no lock | fixed: `SiteLock("ai_settings")` (two at once: 2 of 2 processes pass in the full local pass) |
| `menu_tree_test` | `a_link_is_active_on_every_page_under_its_path_and_home_only_on_home` | process-local lock: the `/` link of menu `main` under `MENU_CACHE` | fixed: 40 of 40 processes pass |
| `message_slot_test` | `a_permanent_refusal_stops_the_chain`, `a_temporary_refusal_falls_over_to_the_next_provider`, `the_operator_sender_id_reaches_the_provider_and_the_row`, `the_twilio_plugin_meets_the_message_send_contract` | process-local lock: Twilio `account_sid`, `auth_token`, base URL under `TWILIO_TURN` | fixed: 40 of 40 processes pass |
| `moderation_workflows_test` | `config_import_of_a_role_granting_a_derived_permission_lists_it_on_the_grid` | whole-network page size: the permission grid lists every role and passes the 4 MiB read cap | fixed: the grid read under `common::GRID_BODY_CAP` (64 MiB) (two at once: 2 of 2 processes pass in the full local pass) |
| `network_sites_admin_test` | `a_plugin_assigned_on_the_screen_runs_on_that_site_only`, `a_policy_form_opened_before_another_save_never_undoes_it` | process-local lock: the probe plugin's catalogue, policy and site rows under the file's turn lock | fixed: 40 of 40 processes pass |
| `not_found_log_test` | `clear_resolved_removes_entries_a_live_alias_or_item_now_answers_for`, `clear_resolved_removes_an_entry_an_existing_items_item_uuid_now_answers_for` | pattern cleanup or count: `clear_resolved` sweeps the whole 404 log and counts what it removed | fixed: `SiteLock("not_found_log_sweep")` around both tests (two at once: 2 of 2 processes pass in the full local pass) |
| `page_builder_components_test` | `each_footer_mode_saves_and_renders_its_footer` | fixed names: tile `pb_footer_cta` | fixed: `SiteLock("tile:pb_footer_cta")` around the test (two at once: 2 of 2 processes pass in the full local pass) |
| `page_cache_test` | `a_head_after_a_stored_get_is_a_hit_with_no_body`, `a_hit_carries_the_cache_control_and_tags_a_miss_carries`, `a_recorded_write_evicts_exactly_the_pages_it_changed`, `a_request_with_the_session_cookie_never_gets_the_stored_page`, `a_second_anonymous_get_is_served_from_the_page_cache`, `a_write_that_lands_while_a_render_is_in_flight_leaves_no_stale_entry`, `clearing_every_cache_evicts_every_stored_page`, `host_and_scheme_are_separate_entries`, `losing_the_version_hash_makes_every_stored_page_miss`, `nothing_is_stored_for_what_must_not_be_shared`, `the_front_page_listing_is_evicted_when_any_item_is_saved` | connections run out: a `TestApp` per test and seed pools: connections run out (PoolTimedOut) | fixed: `build_app` closes each app's pool when the test ends; `TEST_SERIAL` is `SiteLock("page_cache_purge")`, and the tests hold `SiteLock("maintenance_mode")` shared (the maintenance test alone) (two at once: 2 of 2 processes pass in the full local pass) |
| `password_policy_test` | `a_character_class_rule_is_enforced_when_switched_on`, `a_language_prefixed_change_and_logout_reach_their_handlers`, `a_minimum_above_twelve_is_enforced_on_registration_change_and_admin_add`, `a_policy_that_cannot_be_read_refuses_rather_than_weakens`, `password_fields_carry_the_sites_minimum`, `resetting_to_the_same_password_does_not_renew_it`, `the_expired_password_cannot_be_chosen_again` | process-local lock: the password policy and registration mode under `POLICY` | fixed: 40 of 40 processes pass |
| `performance_test` | `a_carousel_and_a_gallery_cost_the_same_at_5_and_20_rows`, `a_grid_and_a_table_cost_the_same_at_5_and_20_rows`, `a_lens_listing_costs_the_same_at_5_and_20_rows`, `admin_comments_list`, `admin_content_landing`, `admin_content_list`, `admin_dashboard`, `admin_files_list`, `admin_people_landing`, `admin_people_list`, `admin_reports_landing`, `admin_user_edit`, `api_token_create`, `category_page`, `comment`, `front_page`, `item_page_with_comments`, `one_more_query_on_the_item_page_fails_its_test`, `password_change`, `registration_form`, `search`, `the_promoted_front_page_costs_the_same_at_5_and_10_items` | fixed Redis database: fixed Redis database 13: `FLUSHDB` and the cold start delete the other copy's sessions | fixed: each process claims one of Redis databases 13, 14 and 15 by a PostgreSQL advisory lock held for its life, and links its plugins in a directory of its own (two at once: 2 of 2 processes pass in the full local pass); B575ai: `one_more_query_on_the_item_page_fails_its_test` (full selection run [50661572984](https://github.com/jeremyandrews/trovato/actions/runs/50661572984), run 3, lane B, seed 746547542: 10 statements for 9) was counts disturbed inside one copy, not by the other: `the_promoted_front_page_costs_the_same_at_5_and_10_items` wrote `site_front_page` and let go of the site, and its cleanup wrote it again outside any turn; the `SiteConfig` bump's clear emptied the view counter's cached `count_content_views` between the item page's warm-up and its measured request, which read it again (`select:site_config:897f0424` twice). Fixed: the site gives a test its turn only once `cache::generation::settled` says every bump the process sent has been acted on (an event, not the 750 ms sleep), cleanups that write a cached setting or a gather hold the site alone, and the Redis claim also takes `tenant_isolation_test`'s lock for databases 14 and 15, which its scale measurements empty (two at once, 20 runs: 40 of 40 processes pass) |
| `permission_grid_save_test` | `a_delegate_can_still_grant_a_permission_they_hold`, `a_delegate_cannot_grant_their_own_role_a_permission_they_lack`, `a_delegate_cannot_revoke_a_permission_they_lack`, `a_grant_the_grid_never_rendered_survives_a_save`, `a_grid_save_whose_event_fails_for_one_role_changes_no_role`, `a_posted_name_the_grid_does_not_render_is_not_granted`, `a_rendered_permission_left_checked_is_kept`, `a_rendered_permission_left_unchecked_is_removed`, `ticking_one_box_does_not_disturb_an_invisible_grant` | whole-network page size: the permission grid lists every role and passes the 4 MiB read cap | fixed: the grid read under `common::GRID_BODY_CAP`; `GRID_SAVE_LOCK` is `SiteLock("permission_grid")`, taken on each test's first line, before it makes a role (two at once: 2 of 2 processes pass in the full local pass) |
| `plugin_api_lazy_csrf_test` | `a_bearer_request_mints_nothing_and_gets_an_empty_token`, `a_signed_in_user_posts_a_form_page_end_to_end` | fixed names: addresses `lazy@test.local` and `lazy2@test.local` | fixed: each address from the user's own name (two at once: 2 of 2 processes pass in the full local pass) |
| `plugin_api_test` | `openapi_lists_plugin_routes_and_every_listed_path_is_served` | state left by another target: `trovato_groups` left enabled by another target; its routes are listed and 404 | fixed: the app is built with `trovato_groups` off under `SiteLock("plugin_trovato_groups")` and its status put back; every test holds `SiteLock("plugin_api")`; sign-in accounts from `common::owned_login` (a name per call, removed by `defer_cleanup`), which a fresh database otherwise saw both copies insert at once (two at once, 20 runs: 40 of 40 processes pass) |
| `plugin_background_mail_test` | `a_queue_worker_sends_mail_and_spends_the_bucket` | process-local lock: the fixture's `plugin_queue` rows, outbox and mail bucket under `SERIAL` | fixed: 40 of 40 processes pass |
| `plugin_db_batch_test` | `cache_generations_bump_once_after_a_commit_and_not_after_a_rollback` | counts disturbed: the network-wide lens cache generation, bumped by the other copy | fixed: `SiteLock("cache_generation:lenses")` around the counted test (two at once: 2 of 2 processes pass in the full local pass) |
| `plugin_field_kinds_test` | (whole file) | unguarded network-wide state: both copies install, enable and disable the fixture's `plugin_status` row while booting the "on" and "off" apps | fixed: `SiteLock("plugin:trovato_field_kind_ref")` around building both apps (two at once, 20 runs: 40 of 40 processes pass) |
| `plugin_item_api_test` | `get_item_drops_a_field_the_user_may_not_view`, `save_item_runs_the_field_gate` | state left by another target: `field_rules` left replaced by `field_access_group_roles_test`'s interleaved restore | fixed by the writer: `field_access_group_roles_test` holds `SiteLock("plugin:trovato_field_access_ref")`; here the unpublished-item query uses a type of its own and the revert test forgets its own titles (two at once: 2 of 2 processes pass in the full local pass) |
| `plugin_mail_rate_limit_test` | `a_queue_worker_past_the_mail_limit_is_refused`, `a_queue_worker_within_the_mail_limit_reaches_past_the_bucket`, `the_bucket_is_consumed_by_the_attempt_itself` | process-local lock: the `plugin:test_queue_worker` mail bucket and queue under `SERIAL` | fixed: 40 of 40 processes pass |
| `plugin_mail_test` | `a_plugin_sends_mail_to_the_site_contact_address`, `an_attachment_arrives_as_a_mime_part`, `with_no_site_contact_address_the_send_is_refused` | process-local lock: `site_mail` under `SITE_MAIL_LOCK` | fixed: `SiteLock("site_mail")`, the name `contact_form_test` takes; each send empties the fixture plugin's `mail` bucket first (two at once, 20 runs: 40 of 40 processes pass) |
| `plugin_mail_to_address_test` | `no_log_line_contains_the_address`, `the_per_plugin_bucket_refuses_past_its_limit` | process-local lock: the `mail_addresses` plugin bucket under `BUCKET_LOCK` | fixed: 40 of 40 processes pass |
| `plugin_mail_to_user_cron_test` | `tap_cron_mails_a_member` | unguarded network-wide state: the fixture's target key and queue rows | fixed: `SiteLock("plugin_test_queue_worker")` around the test (two at once, 20 runs: 40 of 40 processes pass) |
| `plugin_mail_to_user_test` | `a_member_is_mailed_with_an_unsubscribe_link_and_headers`, `the_per_recipient_and_per_plugin_buckets_refuse_past_their_limits` | process-local lock: the plugin bucket and the outbox under `BUCKET_LOCK` | fixed: 40 of 40 processes pass; BG106b also: `a_forged_token_changes_nothing`, which counts every opt-out, holds `BUCKET_LOCK` (two at once, 20 runs: 40 of 40 processes pass) |
| `plugin_permissions_test` | (whole file) | whole-network page size: bodies, the permission grid among them, read under a 4,000,000 byte cap | fixed: bodies read under `common::GRID_BODY_CAP` (two at once: 2 of 2 processes pass in the full local pass) |
| `plugin_query_test` | (whole file) | fixed names: seam types `b80q_site`, `b80q_news`, `b80q_docs`, whose newest rows every test reads | fixed: `ensure_types` takes `SiteLock("plugin_query_types")` (two at once: 2 of 2 processes pass in the full local pass) |
| `plugin_queue_shared_test` | `shared_queue_push_to` | unguarded network-wide state: `plugin_queue` rows deleted and drained with no lock | fixed: `SiteLock("plugin_queue_shared_owner")` around the test (two at once: 2 of 2 processes pass in the full local pass) |
| `plugin_queue_v2_test` | `a_drain_pass_stops_at_its_time_budget`, `a_job_that_burns_its_cpu_budget_is_dead_lettered_not_retried`, `a_job_that_waits_past_the_wall_clock_ceiling_is_cut_off`, `a_job_that_will_not_return_is_abandoned_and_requeued`, `cap_is_measured_per_plugin_not_across_plugins`, `concurrent_drains_deliver_each_job_exactly_once`, `higher_priority_jobs_drain_first`, `per_plugin_cap_bounds_a_flood`, `unexhausted_job_with_expired_lease_is_still_reclaimed` | process-local lock: the `test_queue_worker` queue, deleted and drained, under `SERIAL` | fixed: 40 of 40 processes pass |
| `plugin_route_share_test` | `a_second_plugin_of_one_shape_on_a_site_is_refused` | process-local lock: fixture plugin catalogue, policy and site rows under `PLUGIN_TURN` | fixed: 40 of 40 processes pass |
| `plugin_site_tables_test` | `the_backfill_counts_only_rows_that_land_on_the_site`, `the_backfill_moves_only_network_rows_onto_the_one_assigned_site` | process-local lock: `test_site_tables` policy and site rows, network rows, under `NETWORK_ROWS` | fixed: 40 of 40 processes pass |
| `plugin_test` | `a_read_that_writes_is_stopped_by_the_read_only_transaction`, `query_raw_cannot_delete_through_a_cte` | fixed names: fixed table `rawguard_victim` and sequence `rawguard_seq` | fixed: table and sequence names carry a fresh UUID (`rawguard_victim_<uuid>`, `rawguard_target_<uuid>`, `rawguard_seq_<uuid>`) (two at once, 20 runs: 40 of 40 processes pass) |
| `plugin_write_clears_cache_test` | `a_plugin_execute_raw_write_clears_this_servers_item_cache_at_once`, `a_plugin_structured_write_clears_this_servers_item_cache_at_once` | process-local lock: the fixture's one step slot under `TURN` | fixed: `SiteLock("search_enqueue_step")`, the name `search_index_writers_test` takes (two at once: 2 of 2 processes pass in the full local pass) |
| `promote_test` | `a_new_item_takes_its_types_promote_and_sticky_defaults` | fixed names: type `b158_promote_default`, whose defaults its form rewrites | fixed: `SiteLock("b158_promote_default_type")` around the test (two at once: 2 of 2 processes pass in the full local pass) |
| `rate_limit_roles_test` | `e2e_login_rate_limit_blocks_after_threshold` | shared rate-limit bucket: a login bucket IP built from the UUIDv7 timestamp digits: the same in both copies | fixed: the login IP from `common::test_ip_for` over a `common::username`; the registration test takes `SiteLock("user_registration")` (two at once: 2 of 2 processes pass in the full local pass) |
| `raw_sql_read_gate_test` | `a_writing_cte_passes_a_keyword_check_and_not_a_read_only_transaction` | fixed names: fixed table `raw_sql_read_gate_probe` | fixed: the probe table named with a fresh UUID per run (two at once, 20 runs: 40 of 40 processes pass) |
| `record_gather_fixture_test` | `lightweight_record_gather_enforces_published_and_field_access` | unguarded network-wide state: empties `record_event` and expects only its own two rows | fixed: the test runs in `SiteLock("plugin:trovato_record_ref")` (two at once, 20 runs: 40 of 40 processes pass) |
| `record_gather_projection_test` | `a_denied_field_listed_under_a_long_label_is_removed`, `an_empty_fields_record_gather_returns_only_declared_fields` | unguarded network-wide state: the shared `record_leak` table and the reference plugin switched off by cleanup | fixed: the plugin's status row and the `record_leak` table creation under `SiteLock("plugin:trovato_record_ref")`; sign-in accounts from `common::username` (two at once, 20 runs: 40 of 40 processes pass) |
| `recovery_flow_test` | `the_full_recovery_flow_grants_only_a_scoped_reset_then_a_session` | fixed names: fixed user `rec_full`: the other copy regenerates its recovery codes | fixed: every test holds `SiteLock("account_recovery")`; sign-in accounts from `common::owned_login` (a name per call, removed by `defer_cleanup`), which a fresh database otherwise saw both copies insert at once (two at once, 20 runs: 40 of 40 processes pass) |
| `redirect_account_routes_test` | `no_stored_redirect_takes_over_a_kernel_account_route` | fixed names: redirect rows on fixed account paths | fixed: `SiteLock("redirect_account_routes_test:no_stored_redirect_takes_over_a_kernel_account_route")` around the test (two at once: 2 of 2 processes pass in the full local pass) |
| `redirect_under_user_test` | `a_stored_user_profile_redirect_is_served`, its `?q=` variant, `the_admin_form_refuses_a_kernel_account_route_and_accepts_user_1`, `the_api_refuses_a_kernel_account_route_and_accepts_user_1` | process-local lock: redirects from `/user/1` and the account paths under `USER_1` | fixed: 40 of 40 processes pass |
| `redis_reuse_test` | `page_views_open_no_redis_connection_of_their_own` | process-local lock: Redis `total_connections_received`, counted under `TURN` | fixed: 40 of 40 processes pass |
| `registration_mode_test` | `the_open_mode_opens_the_register_route`, `the_admin_only_mode_closes_the_register_route`, `saving_the_mode_removes_the_superseded_boolean`, `a_stored_closed_mode_still_closes_registration`, `registration_is_closed_by_default`, `the_registration_submission_is_gated_as_well` | process-local lock: the registration mode under `REGISTRATION` | fixed: `SiteLock("user_registration")` (two at once: 2 of 2 processes pass in the full local pass) |
| `retention_test` | `an_expired_item_is_deleted_with_its_alias_and_search_entry_and_others_stay` | process-local lock: `enforce_retention` deletes every expired item, under `ENFORCE` | fixed: 40 of 40 processes pass |
| `ritrovo_paired_consumer_test` | `importer_worker_runs_through_v2_drain` (full selection run [50618364439](https://github.com/jeremyandrews/trovato/actions/runs/50618364439), run 1, both lanes, seeds 1036977526 and 1036977527: "worker returned → job consumed", 2 and 0 for 1) | process-local lock (B575ag): `ritrovo_importer`'s `plugin_queue` rows under the file's `SERIAL` mutex; each copy deleted or drained the other's job. Also the importer staged under the fixed `CARGO_TARGET_TMPDIR`, which the other copy rewrote while this one loaded it | fixed: `serial` also holds `SiteLock("plugin:ritrovo_importer")` and installs the TLS provider; the importer is staged in a `tempfile::tempdir()` of its own (two at once, 20 runs: 40 of 40 processes pass) |
| `roles_admin_test` | `the_permission_grid_links_back_and_names_each_permissions_owner` | whole-network page size: the permission grid lists every role and passes the 4 MiB read cap | fixed: the grid read under `common::GRID_BODY_CAP` (two at once: 2 of 2 processes pass in the full local pass) |
| `scheduled_publishing_form_test` | `an_item_scheduled_through_the_form_is_published_within_a_second` | unguarded network-wide state: both copies run a timer scheduler scoped to the same plugin over the same timer table, and the plugin's status row is switched off by the other copy | fixed: the two scheduler tests hold `SiteLock("timers:trovato_scheduled_publishing")`; the status row under `SiteLock("plugin:trovato_scheduled_publishing")` (two at once, 20 runs: 40 of 40 processes pass) |
| `scheduled_publishing_page_test` | `the_scheduled_page_lists_scheduled_items_for_the_holder_of_the_permission` | state left by another target: `scheduled_publishing_form_test` left its scheduled items, which sort ahead of this test's on the 50-row page | fixed by the writer: `scheduled_publishing_form_test` removes its items and their timers (two at once, 20 runs: 40 of 40 processes pass) |
| `scolta_contract_test` | `a_followup_prefers_the_current_turns_results_within_the_quota`, `a_spent_budget_degrades_for_the_bundle_and_stays_429_for_others`, `a_stage_that_is_off_degrades_for_the_bundle_and_stays_404_for_others`, `followup_accepts_the_bundle_request_and_returns_remaining`, `summarize_accepts_the_bundle_request_and_builds_context_on_the_server` | process-local lock: `ai_providers`, `ai_defaults`, `search`, `ai_token_budgets` under `LOCK` | fixed: 40 of 40 processes pass |
| `search_access_test` | `the_chat_rag_context_drops_fields_the_viewer_may_not_see`, `the_pagefind_export_is_built_as_the_anonymous_visitor` | state left by another target: `field_rules` left replaced by `field_access_group_roles_test`'s interleaved restore | fixed by the writer: `field_access_group_roles_test` holds `SiteLock("plugin:trovato_field_access_ref")`; no change here (two at once: 2 of 2 processes pass in the full local pass) |
| `search_ai_answer_test` | `anthropic_thinking_block_first_gives_the_whole_answer`, `openai_array_content_gives_the_whole_answer`, `openai_reasoning_content_never_reaches_the_answer`, `openai_string_content_gives_the_answer` | process-local lock: `ai_providers`, `ai_defaults` under `LOCK` | fixed: 40 of 40 processes pass |
| `search_ai_lockdown_test` | `an_anonymous_caller_is_capped_once_the_default_budget_is_spent`, `context_drops_a_field_the_viewer_may_not_see`, `followup_accepts_roles_regardless_of_case`, `followup_appends_only_visible_results`, `followup_conversation_is_bounded_in_aggregate`, `summarize_resolves_a_result_url_through_its_alias`, `summary_size_counts_characters_not_bytes` | process-local lock: `ai_providers`, `ai_defaults`, `search`, `ai_token_budgets` under `LOCK` | fixed: 40 of 40 processes pass |
| `search_analytics_test` | `rows_older_than_the_retention_window_are_deleted` | pattern cleanup or count: the retention prune deletes and counts every old `search_query_daily` row, the other copy's too | fixed: `SiteLock("search_daily_prune")` around the test (two at once: 2 of 2 processes pass in the full local pass) |
| `search_index_gates_test` | `gate_1_incremental_updates_equal_a_full_build_of_the_same_state`, `gate_3_pagefind_js_finds_each_change_right_after_its_update` | connections run out: a private pool per gate on top of the shared one (PoolTimedOut) | fixed: private pools of 3, not 4; each fork's pool closed after its full build; the fixture's index pool 2, not 4 (two at once: 2 of 2 processes pass in the full local pass) |
| `search_index_writers_test` | `a_plugin_raw_write_is_queued_by_the_database_and_search_index_enqueue_names_it`, `publishing_a_workspace_queues_its_items_with_the_move`, `scheduled_publishing_goes_through_the_item_api_and_reaches_the_index` | unguarded network-wide state: real cron drains the shared `search_index_queue`, with no lock | fixed: every test holds `SiteLock("search_index_queue")`; the plugin step runs under `SiteLock("search_enqueue_step")`; the plugin app builds with `trovato_search` off; both schedule dates in one write (two at once: 2 of 2 processes pass in the full local pass) |
| `search_query_test` | `a_bare_word_matches_a_longer_word_sharing_its_prefix`, `a_leading_dash_still_excludes_a_word`, `a_miss_and_a_query_with_no_searchable_word_say_which`, `a_prefix_match_never_matches_on_a_shared_suffix_alone`, `a_quoted_phrase_does_not_prefix_match`, `b160_punctuation_and_tsquery_operators_still_answer_200`, `or_between_words_still_matches_either`, `search_without_access_content_is_refused_the_same_way_as_without_search_content`, `special_characters_in_a_query_search_instead_of_failing`, `two_leading_dashes_on_a_word_cancel_back_to_a_plain_match` | process-local lock: `search content` and `access content` on the anonymous role under `SERIAL` | fixed: 40 of 40 processes pass |
| `search_sentiment_test` | `a_reply_outside_the_three_labels_counts_nothing`, `the_followup_answers_before_the_classifier_and_the_label_is_counted` | process-local lock: `ai_providers`, `search`, today's `search_daily` row under `SERIAL` | fixed: 40 of 40 processes pass |
| `search_settings_test` | `expansion_switched_off_is_refused_before_any_provider_call`, `followup_rejects_a_conversation_over_the_turn_cap`, `saving_the_form_changes_the_search_page_config`, `summary_and_followup_switched_off_are_refused` | process-local lock: `search` and the AI settings under `SETTINGS` | fixed: 40 of 40 processes pass |
| `security_event_atomicity_test` | (whole file) | unguarded network-wide state: the registration mode saved and restored by `open_registration` with no lock | fixed: `open_registration` takes `common::USER_REGISTRATION` (two at once: 2 of 2 processes pass in the full local pass) |
| `semantic_embed_test` | `a_provider_failure_dead_letters_and_marks_the_item_failed`, `a_save_queues_the_embedding_and_the_drain_writes_it`, `a_superseded_job_is_dropped_without_a_provider_call`, `a_turn_puts_back_the_plugin_rows_it_found`, `the_backfill_queues_items_not_indexed_under_the_current_model`, `the_cron_sweep_fills_an_item_with_no_embedding`, `with_ai_search_off_the_item_stays_pending` | process-local lock: every `trovato_semantic` queue and embedding row parked and restored under `SERIAL` | fixed: 40 of 40 processes pass |
| `session_management_test` | `a_login_appears_in_the_session_index_with_device_metadata`, `last_seen_writes_are_throttled`, `revoke_others_keeps_the_calling_session`, `the_session_index_survives_a_cycle_id` | fixed names: fixed users `sess_index`, `sess_others`, `sess_cycle`, `sess_throttle` | fixed: a `SiteLock("session_management_test:<test>")` per test around its fixed users; sign-in accounts from `common::owned_login` (a name per call, removed by `defer_cleanup`), which a fresh database otherwise saw both copies insert at once; the password-change account is its own, so its `password` bucket starts empty (two at once, 20 runs: 40 of 40 processes pass) |
| `signup_link_test` | `the_login_page_links_to_sign_up_in_each_open_mode_with_the_language_prefix` | process-local lock: `user_registration` under `REGISTRATION` | fixed: 40 of 40 processes pass |
| `site_implicit_roles_test` | `a_site_choice_plugin_runs_on_the_network_host_only_when_enabled_there`, `an_assigned_plugin_runs_on_its_site_and_on_the_network_host_only_when_enabled_there` | process-local lock: the `bg52b_routes` catalogue, policy and site rows under `PLUGIN_TURN` | fixed: 40 of 40 processes pass |
| `site_own_config_test` | `a_site_import_stores_its_name_slogan_front_page_and_plugin_settings`, `a_plugin_variable_follows_the_sites_own_plugin_choice`, `a_plugin_reads_its_sites_own_settings` | unguarded network-wide state: the `bg52a_own_config` plugin's status row | fixed: `SiteLock("plugin_status:bg52a_own_config")` around the three tests (two at once: 2 of 2 processes pass in the full local pass) |
| `site_plugin_screen_test` | `a_policy_changed_between_the_page_and_the_save_refuses_the_row`, `a_site_owner_switches_an_optional_plugin_on_and_off` | process-local lock: the `bg68_*` catalogue plugins and their policy under `CATALOGUE_TURN` | fixed: 40 of 40 processes pass |
| `site_problems_test` | (whole file) | unguarded network-wide state: the registration mode saved and restored by `open_registration` with no lock | fixed: `open_registration` takes `common::USER_REGISTRATION` (two at once: 2 of 2 processes pass in the full local pass) |
| `sitemap_chunks_test` | `an_item_edited_between_two_chunk_reads_is_not_listed_twice`, `an_item_whose_exclusion_field_is_checked_is_left_out_and_its_siblings_are_not`, `an_item_written_while_the_boundary_list_is_cached_is_listed_at_once`, `the_chunks_together_list_each_item_once_newest_change_first`, `the_index_lists_one_chunk_per_chunk_size_items_with_the_newest_change` | fixed names: fixed types `b501_*`, deleted with their items by cleanup | fixed: types named by `own` with a UUIDv7's random tail; `EXCLUSIONS` is `SiteLock("sitemap_exclusions")` (two at once: 2 of 2 processes pass in the full local pass) |
| `slots_test` | `startup_refuses_a_plugin_that_is_not_enabled`, `the_admin_refuses_to_disable_the_plugin_filling_a_slot` | process-local lock: `trovato_mail_postmark`'s `plugin_status` row under `STATUS_TURN` | fixed: 40 of 40 processes pass; sign-in accounts from `common::owned_login` (a name per call, removed by `defer_cleanup`), which a fresh database otherwise saw both copies insert at once |
| `smtp_config_source_test` | (whole file) | process-local lock: `smtp_*` rows under `SMTP_KEYS_LOCK`; the site form posts back the registration mode | fixed: each test runs inside `SiteLock("smtp_keys")` (`hold_while`); `post_site_form` takes `common::USER_REGISTRATION` (two at once: 2 of 2 processes pass in the full local pass) |
| `spam_moderation_test` | `a_pending_comment_stays_pending_when_classification_is_unavailable` (full selection run [50578193883](https://github.com/jeremyandrews/trovato/actions/runs/50578193883), run 1, lane B, seed 1378737104: "the job must survive to be retried") | process-local lock (B575ag): `trovato_spam`'s `plugin_queue` rows under the file's `SERIAL` mutex; the other copy's `clean_queue` or drain took this copy's job | fixed: `serial` also holds `SiteLock("plugin:trovato_spam")` around each test, and installs the TLS provider, without which the target's own binary panicked "No provider set" (two at once, 20 runs: 40 of 40 processes pass) |
| `stage_admin_test` | `clearing_the_only_default_is_refused` | unguarded network-wide state: the default stage, moved and dropped with no lock | fixed: `SiteLock("default_stage")` around the two tests that move or clear the default (two at once: 2 of 2 processes pass in the full local pass) |
| `stage_workflow_test` | `a_user_holding_the_transition_permission_moves_an_item`, `save_item_moves_by_the_same_rule`, `the_bulk_action_moves_only_what_the_user_may_move`, `the_items_alias_and_menu_link_move_with_it`, `the_stage_selector_lists_only_the_reachable_stages` | process-local lock: `workflow.editorial` and the default stage under `SITE_WIDE` | fixed: 40 of 40 processes pass |
| `system_log_login_test` | `a_failed_login_logs_the_username_and_never_the_password_and_retention_caps_rows` | pattern cleanup or count: the retention cap prunes and counts the whole `system_log` | fixed: `SiteLock("system_log_prune")` around the test (two at once: 2 of 2 processes pass in the full local pass) |
| `teaser_lens_test` | `every_teaser_says_what_it_said_before_lenses` | pattern cleanup or count: `seed_post` deletes every item titled `LIKE '%zqteasersnapshot%'` | fixed: `SiteLock("teaser_snapshot")` around the test (two at once: 2 of 2 processes pass in the full local pass) |
| `tenant_isolation_test` | (whole file); BG106e: `seed item type` (`a_network_item_type_serves_every_site_and_no_site_edits_it` and others) | whole-network page size: bodies read under an 8 MiB cap; BG106e: [lock order across sites](#lock-order-across-sites), the fixture type seed deadlocked (`40P01`) with a cleanup deleting two sites in one statement | fixed: bodies read under `common::GRID_BODY_CAP` (two at once: 2 of 2 processes pass in the full local pass); BG106e: a statement deleting sites waits, before it locks a row, for every type being made (BG96) or deleted (BG106e) (the target two at once, 20 runs: 40 of 40 processes pass, no deadlock in the server log; `principals_test` two at once, 20 runs: 40 of 40) |
| `tenant_one_domain_test` | `tenant_a_site_lives_at_its_machine_name_under_the_apex` | fixed names: fixed site machine name `jibnotes`, deleted by the other copy's seed | fixed: a `SiteLock("tenant_one_domain_test:<test>")` per test around its fixed site (two at once: 2 of 2 processes pass in the full local pass) |
| `text_translate_slot_test` | `a_field_the_editor_may_not_view_is_never_translated`, `a_link_title_is_translated_and_a_field_named_prefill_saves`, `the_built_in_provider_is_held_to_use_ai_and_charges_the_editor`, `the_built_in_provider_meets_the_contract`, `the_fixture_plugin_meets_the_contract` | process-local lock: `ai_providers`, `ai_defaults`, the fixture plugin's status under `TURN` | fixed: 40 of 40 processes pass |
| `timer_plugin_test` | (whole file) | process-local lock: the fixture's timers under `SERIAL`; a scheduler in the other copy claims them too | fixed: `serial` also takes `SiteLock("plugin:test_timer")` (two at once: 2 of 2 processes pass in the full local pass) |
| `tokenizer_parity` | `each_page_alone_matches_a_full_cli_build`, `the_stress_corpus_matches_a_full_cli_build` | not a collision: nothing shared: the fragments differ from the CLI's in both lanes, every run | fixed by BG106f (#707): passes in both lanes of full selection run [50578193883](https://github.com/jeremyandrews/trovato/actions/runs/50578193883) |
| `tools_forms_items_test` | `cloning_by_the_form_and_by_the_tool_makes_the_same_draft` | pattern cleanup or count: clones counted by `title LIKE '%B419h clone%'`, the other copy's too | fixed: clones counted by this run's own unique title (two at once: 2 of 2 processes pass in the full local pass) |
| `trovato_ai_field_rules_test` | `a_stored_field_rule_is_applied_on_item_save`, `disabled_field_rules_skip_the_provider_and_save_the_item` | process-local lock: `ai_providers`, `ai_defaults`, `field_rules`, `ai_switch` under the file's lock; fixed type `b374_note` | fixed: 40 of 40 processes pass |
| `tutorial_test` | `test_part01_step03_item_viewable_as_html`, `test_part01_step05_aliases_resolvable_by_middleware_lookup`, `test_part01_step05_pathauto_generates_conference_aliases` | fixed names: fixed user `tut_view` and the shared conference aliases | fixed: every test holds `SiteLock("tutorial_data")`, and the alias tests `SiteLock("pathauto_patterns")`, the name `integration_test` takes; sign-in accounts from `common::owned_login` (a name per call, removed by `defer_cleanup`), which a fresh database otherwise saw both copies insert at once (two at once, 20 runs: 40 of 40 processes pass) |
| `update_banner_test` | `an_admin_sees_an_alarm_for_a_security_release`, `no_banner_when_the_stored_release_is_older_than_the_running_one` | process-local lock: `update_status` under `BANNER_LOCK` | fixed: 40 of 40 processes pass |
| `upload_limits_test` | `a_refused_file_record_does_not_block_its_later_deletion`, `a_role_limit_raises_the_limit_for_its_holders`, `import_refuses_an_over_limit_file_per_record_and_continues`, `nothing_set_means_ten_mebibytes`, `the_admin_page_saves_and_validates_the_limits`, `the_anonymous_role_applies_to_the_anonymous_user`, `the_block_editor_upload_enforces_the_limit`, `the_limit_the_server_reports_to_a_form_is_the_one_enforced`, `the_shown_limit_is_reachable_by_some_allowed_type`, `the_type_limit_caps_a_role_limit` | process-local lock: `upload_limits` under `LIMITS` | fixed: 40 of 40 processes pass |
| `url_alias_test` | every test in the file | fixed names: fixed aliases (`/about-us`, `/my-page`, `/original-path`, ...) | fixed: a `SiteLock("url_alias_test:<test>")` per test (two at once: 2 of 2 processes pass in the full local pass) |
| `user_export_plugins_test` | `large_sets_are_complete_and_a_failed_read_is_named`; `plugins_contribute_only_the_asking_accounts_rows` (full selection run [50500229207](https://github.com/jeremyandrews/trovato/actions/runs/50500229207), run 1, lane A, seed 539420791: `export["plugins"]["test_user_export"]` was `Null`) | fixed names (BG106c): 501 editing locks on entity ids `n1` to `n501`, the table's whole key, in both copies (duplicate key `editing_lock_pkey`); process-local lock (B575ag): the six plugins' `plugin_status` rows under the file's `PLUGIN_STATE` mutex, so the other copy's restore removed the fixture's row mid-export | fixed: entity ids under a prefix from `common::owned_name`; `PLUGIN_STATE` is `SiteLock("plugin:test_user_export")`, and each test also holds `SiteLock("plugin:trovato_record_ref")`, the record targets' name for that plugin's row (two at once, 20 runs: 40 of 40 processes pass) |
| `user_without_mail_test` | (whole file) | unguarded network-wide state: the registration mode saved and restored by `set_registration` with no lock | fixed: `set_registration` takes `common::USER_REGISTRATION` (two at once: 2 of 2 processes pass in the full local pass) |
| `webauthn_authentication_test` | `a_counter_regression_is_rejected_and_flags_without_revoking` | fixed names: fixed user `wa_auth_counter`, whose credentials the other copy deletes | fixed: a `SiteLock("webauthn_authentication_test:<test>")` per test around its fixed users (two at once: 2 of 2 processes pass in the full local pass) |
| `webauthn_management_test` | every test in the file | fixed names: the fixed users `fresh_user` clears of credentials | fixed: a `SiteLock("webauthn_management_test:<test>")` per test (two at once: 2 of 2 processes pass in the full local pass) |
| `webauthn_registration_test` | every test in the file | fixed names: usernames from the UUIDv7's first 12 hex digits, its timestamp | fixed: usernames from the random tail (`[20..]`), and a `SiteLock("webauthn_registration_test:<test>")` per test (two at once: 2 of 2 processes pass in the full local pass) |
| `webhooks_delivery_test` | `a_not_found_dead_letters_on_the_first_attempt`, `a_private_address_off_the_allowlist_is_refused`, `a_server_error_is_retried_until_it_succeeds`, `an_item_insert_is_delivered_signed_after_the_queue_drains`, `cron_prunes_old_deliveries`, `endpoints_that_should_not_hear_do_not`, `update_delete_and_comment_events_are_delivered` | process-local lock: `trovato_webhooks` queue rows and endpoints under `TURN` | fixed: 40 of 40 processes pass |

## Process-local lock

**Shared thing.** A `site_config` key (the AI provider and switch, the
registration mode, upload limits, the comment default, a plugin's API URL),
a built-in role's grants, a plugin's catalogue and policy rows, a shared
queue or Redis key. The file already knew: it serialized its tests with a
file-level `static LOCK: tokio::sync::Mutex<()>` held until cleanup.

**Why two processes collide.** That lock is a value in one process's
memory. The second copy has its own, takes it at the same moment, and
changes the same row. One copy restores the setting in the middle of the
other's assertions. When the two save-and-restore pairs interleave (A saves,
B saves A's value, A restores, B restores A's value), the test value stays
behind after both have finished, and later targets fail on it: that is most
of [state left by another target](#state-left-by-another-target).

**Fix (this pull request).** `common::SiteLock` in
`crates/kernel-test-common/src/site_lock.rs`: a lock named for the state it
guards, which takes the in-process lock and then a PostgreSQL advisory lock
under that name, both held until the test's cleanups have run. Every file
in this class declares its lock as `static X: SiteLock =
SiteLock::new("<state>")` and takes it with `X.hold().await` (or
`hold_shared` where it was a read lock). Files that guard the same state use
the same name, so the AI targets also exclude each other.

A `SiteLock` that has to wait asks again every 20 ms on an idle connection
rather than blocking inside `pg_advisory_lock`: a backend blocked in that
call holds a snapshot, and a concurrent index build in the other
process (a migration on a fresh database, or a field index) waits for every
snapshot, so the holder could never finish. For the same reason it migrates
the database before it waits. `hold_while` takes the same turn around a
block of code outside `run_test`, such as a shared app build; a helper in
that block that takes the same lock runs on the same turn. A `SiteLock`
needs `DATABASE_URL`, as `TestApp` does: it never falls back to a default
database, since taking it migrates the database it names.
`hold_across_processes` still blocks inside `pg_advisory_lock`; it has not
deadlocked here, but it carries the same risk.

A few targets needed one more thing than the lock: `plugin_site_tables_test`
and `network_sites_admin_test` reload the plugin policy after taking their
turn, since the other process changed it; `search_ai_lockdown_test` takes
its lock before it creates the person type; `doc_convert_plugin_test` also
guards its queue, not only its build; `signup_link_test` and the email
verification tests in `integration_test` send a client address of their
own, so the two copies do not fill one rate-limit bucket; and
`integration_test`'s comment test names its user, role and type uniquely,
and its registration tests name their accounts with the whole UUID, not its
first 12 hex digits, which are a millisecond timestamp two copies can share.
`appearance_test` takes its turn under the name `theme_sheet_test` and
`theme_choice_test` already lock the same theme keys under.

**Result.** Every target in this class was run two processes at once on one
database, 20 times: each passed 40 of 40 processes, except
`integration_test`, whose locked tests all pass but whose
`e2e_admin_list_users` fails 40 of 40. Each run of that target leaves about
15 accounts behind (named with a random suffix), and the people list is
ordered by name: after a few runs, enough of them sort before
`admin_users_1` to push it off the first page. That is a test that owns
nothing it creates, not a lock; the fix is `defer_cleanup` for the accounts
those tests create. BG106b did that: `e2e_admin_list_users` now signs in
as an account of its own, finds it by name and removes it. BG106b also
moved seven more files whose locks were still process-local
(`account_created_security_test`, `external_login_test`, `plugin_mail_test`,
`plugin_write_clears_cache_test`, `registration_mode_test`,
`smtp_config_source_test`, `timer_plugin_test`) to `SiteLock`: 59 rows in
this class then. B575ag moved three more, found by full selections on
`main`: `ritrovo_paired_consumer_test`, `spam_moderation_test` and
`user_export_plugins_test`: 62 rows now. `file_scan_slot_test` had one
too, behind its connections; its row is under
[connections run out](#connections-run-out).

## Fixed names

**Shared thing.** A row both copies create under one name: users
(`sess_index`, `rec_full`, `wa_auth_counter`), types (`keep_fields_*`,
`lens_cfg_*`, `b501_*`), tables (`test_follow`, `rawguard_victim`), a site
(`jibnotes`), fixed ids. `config_storage_test` cuts a UUIDv7 to its first 8
hex digits, which are its timestamp and equal in both copies.

**Why.** Both copies insert it (duplicate key), or one deletes it on
cleanup while the other uses it (`RowNotFound`, 404, 401).

**Fix.** `common::owned_name` and `common::username` for every row a test
creates, removed by `defer_cleanup`; for fixtures whose fixed ids are the
point (render snapshots), a `SiteLock` around the whole test. BG106b did
this for 29 of the 30 rows in this class (the 18 first found and 12 more):
names from `common::username` or a UUID's random tail where the name is
free, and a `SiteLock` per test or per fixture where the fixed name is the
point; `gather_semantic_test` stayed open. BG106c fixed the two the gate
still failed on BG106b's last head (run
[50226782812](https://github.com/jeremyandrews/trovato/actions/runs/50226782812)):
`gather_semantic_test`, a fixed embedding model and conference items taken by title, and
`user_export_plugins_test`, fixed editing lock ids.

## Unguarded network-wide state

**Shared thing.** As the process-local lock class, with no lock at all:
`language_prefix_default` (`language_admin_test`), the registration mode
(`access_rules_test`), the default stage, the field access and contact
plugins' `plugin_status` rows switched off after a test, the plugin queue,
the search index queue drained by a real cron run.

**Why.** Nothing orders the copies.

**Fix.** A `SiteLock` under the same name the process-local class uses for
that state (`user_registration`, `language_prefix_default`, ...); a test
that switches a shared plugin off stops doing so, or holds the plugin's
lock. BG106b did this for 25 of the 30 rows in this class (10 first found
and 20 more), most of them through `common::USER_REGISTRATION` and
`SiteLock("ai_settings")`. Open: `contact_form_test`,
`field_access_write_test`, `gather_access_test`, `image_metadata_test`
and `record_gather_projection_test`, which still switch a plugin off or
take only a process-local lock.

## State left by another target

**Shared thing.** `language_prefix_default` (pages answer under `/en/`),
`plugin.trovato_field_access_ref.field_rules` (a denied field shows), the
`trovato_groups` plugin left enabled.

**Why.** An earlier target in the same gate run left it set: an interleaved
save and restore (process-local lock), or a writer with no lock at all
(unguarded state). These targets are victims; their own code is fine.

**Fix.** Fixing the writers: `field_access_group_roles_test` is fixed by
this pull request; `language_admin_test`, `edge_cache_test` and the
`trovato_groups` writer belong to the unguarded class. BG106b fixed those
writers and has `TestApp` build its state holding
`SiteLock("language_prefix_default")` shared, which covers 5 of the 6
rows; `form_pipeline_test` is still open, since the other copy's
`restore_plugins` can switch its fixture plugins off while it builds.

## Pattern cleanup or count

**Shared thing.** A cleanup that deletes every account whose name starts with `{prefix}-`, which is
the shape `common::username(prefix)` makes, so it matches the other copy's
accounts; a stale-post sweep by title; a count by a title pattern.

**Why.** The other copy's signed-in admin is deleted mid-test (401), or its
rows are counted.

**Fix.** Delete and count by the exact name or id the test made. BG106b
did this for all 9 rows in this class (4 first found and 5 more); where the
sweep is the point (`clear_resolved`, the retention prunes, the teaser
snapshot) the test holds a `SiteLock` instead.

## Connections run out

**Shared thing.** The database server's connections. `edge_cache_test` and
`page_cache_test` build a `TestApp` per test, and `search_index_gates_test`
a private pool per gate, beside the seed pools.

**Why.** Two copies at the runner's thread count open more connections
than the pools wait for (`PoolTimedOut`).

**Fix.** One app per configuration per process, or smaller private pools.
BG106b fixed all 3 rows: `edge_cache_test` and `page_cache_test` close
each app's pool when the test ends, and `search_index_gates_test` uses
pools of 3, closes each fork's pool after its full build, and the shared
index fixture uses 2 connections, not 4. B575ag fixed a fourth,
`file_scan_slot_test`, the same way as the first two: it closes each app's
pool when the test ends.

## Counts disturbed

**Shared thing.** The network-wide cache generations and the planner's view
of a table another copy is seeding in one long transaction.

**Why.** The other copy's writes land between the warm render and the
counted one, or hold back the xmin horizon that `VACUUM ANALYZE` needs.

**Fix.** A `SiteLock` around the counted section, named for what the
writers change. BG106b did this for all 6 rows in this class (3 first
found and 3 more), `group_test` last. BG106c added `field_constraints_test`, which
the gate still failed on BG106b's last head (run
[50226782812](https://github.com/jeremyandrews/trovato/actions/runs/50226782812)):
its stale-cache test now reads through an item service of its own, whose
cache no watcher clears. A lock does not fix this kind: the bump is sent
from a background task and seen on the next 250 ms poll, so it can land
after the writer has given the lock up.

B575ai found the same race inside one process, in `performance_test`: a
test wrote a site setting and let go of the shared performance site with
the bump still on its way, and the next test's warm visit counted the
read again that the clear caused. The site now waits on an event, not a
sleep: `cache::generation::settled` returns once the bumps the process sent
have reached Redis and every watcher has finished two more polls, the
second of which read them. The performance site settles that way before it
gives a test its turn and between a warm-up and the measured request, and
its cleanups that write cached state hold the site while they do.

## Whole-network page size

**Shared thing.** `/admin/people/permissions`, which renders every role in
the network, read under a 4 MiB cap.

**Why.** Both copies' roles, and those of every other target running, are
on the page at once.

**Fix.** Read the grid for the test's own roles (a role filter, or a larger
cap where the page size is not the point). BG106b took the larger cap,
`common::GRID_BODY_CAP` (64 MiB), for all 7 rows in this class (3 first
found and 4 more); `bulk_action_test` instead narrows the content listing
to an item of its own.

## Shared rate-limit bucket

**Shared thing.** `client_ip_storage_test`'s `password` bucket for peer
`127.0.0.1`, and `rate_limit_roles_test`'s login IP built from the first
bytes of a UUIDv7 (its timestamp).

**Why.** Both copies fill the same bucket.

**Fix.** An address per test from `common::test_ip_for` over a unique name.
BG106b fixed both rows: `rate_limit_roles_test` this way, and
`client_ip_storage_test`, whose peer is always `127.0.0.1`, with
`SiteLock("rate_limit_peer_127.0.0.1")`.

## Fixed Redis database

**Shared thing.** `performance_test` builds its own database per process
but uses Redis database 13 in both, flushes it at start and deletes every
key but its own sessions on each cold start.

**Why.** Each copy deletes the other's signed-in sessions and form tokens
("the member was not signed in"), and the other's cache generation adds a
query.

**Fix.** A key prefix or Redis database per process, or a `SiteLock` around
the performance site. BG106b fixed the one row: each process claims one of
Redis databases 13, 14 and 15 with a PostgreSQL advisory lock held for its
life, and links its plugins in a directory of its own. B575ai: the
claim also takes the lock `tenant_isolation_test`'s scale measurements
hold around emptying databases 14 and 15, so a performance site and a
measurement beside it (two `test-all.sh` lanes) never share one.

## Lock order across sites

**Shared thing.** The `system` role of every site, and its grants. Inserting a network
item type runs `item_type_grant_system_create`, which grants `create
<type> content` to every `system` role, network and site, `FOR KEY SHARE`
of each role in the order it scans `roles`. Deleting a network type runs
`item_type_revoke_system_create`, which deletes those grants across every
site in its own scan order. Deleting a site cascades to its roles and their
grants.

**Why.** A cleanup that deleted two sites in one statement
(`DELETE FROM tenant WHERE id = ANY($1)`) locked the first site's roles and
grants and then waited for the second's, while a concurrent type insert or delete held
the second and waited for the first: a deadlock. With
`log_lock_waits = on` and `deadlock_timeout = 100ms`, 20 two process runs
of `tenant_isolation_test` alone (before the fix) logged two:

```text
Process 2430: DELETE FROM tenant WHERE id = ANY($1)
Process 2087: INSERT INTO item_type (...) ON CONFLICT (type) DO NOTHING ...
  (2430 locking a tuple in "roles" in the cascade
   DELETE FROM ONLY "public"."roles" WHERE $1 = "tenant_id";
   2087 locking a tuple in "roles" in grant_system_create's
   INSERT INTO role_permissions ... FOR KEY SHARE OF r)

Process 5733: DELETE FROM tenant WHERE id = ANY($1)
Process 5614: DELETE FROM item_type WHERE type = $1
  (5733 deleting a tuple in "role_permissions" in the cascade
   DELETE FROM ONLY "public"."role_permissions" WHERE $1 = "role_id";
   5614 deleting one in item_type_revoke_system_create's
   DELETE FROM role_permissions rp USING roles r ...)
```

Both times the cleanup was the victim, which a `let _ =` hid (the two
sites stayed behind); in CI (run 50317935248, shard 6, and B432's shard 2)
and in BG96's flake gate the type seed was, and `.expect("seed item type")`
failed. The multi-site deletes were in `tenant_isolation_test` (three),
`group_access_agreement_test`, `group_listing_leak_test` and
`background_fairness_test`. No product code deletes a site today, but the
rule belongs to the database, not to the callers: an operator's script or
a later site deletion command would meet the same triggers.

**Fix.** One advisory lock, `(96, 1)`, orders the two sides. A statement
deleting sites takes it alone before it locks any row
(`tenant_delete_waits_for_grants`, a statement trigger), and every writer of
every site's `system` grants takes it shared before it touches one:
`grant_system_create` since BG96 (#654, migration
`20261231003401_incompatible_role_machine_names.sql`), and
`item_type_revoke_system_create` since BG106e (migration
`20261231003501_revoke_system_create_waits_for_site_deletes.sql`). The
reproduction above ran before either. `principals_test`'s
`deleting_sites_waits_for_a_type_being_made_before_it_locks_a_role` and
`deleting_sites_waits_for_a_type_being_deleted_before_it_locks_a_grant`
hold a type write open, start a two-site delete, and assert it waits on that
lock and that transaction; without the BG106e migration the second waits on
a `role_permissions` row instead.

## Not a collision

`tokenizer_parity` (pagefind harness) failed identically in both lanes on
both runs: 59 of 70 index files, mostly `fragment/*.pf_fragment`, differ
from a full `pagefind` CLI build. Its output directories are per process.
It needs `PAGEFIND_BIN`, which the gate sets and most local runs do not, so
it is a real byte difference the gate exposes. Its own investigation.
BG106f (#707) fixed the difference; it passes in both lanes since.

## BG106b status

What BG106b fixed, by class (the table above has each target):

- Process-local lock: seven more files whose locks were still in-process
  moved to `SiteLock` (and `image_metadata_test`'s policy lock), and
  `e2e_admin_list_users` owns its account.
- Fixed names: names of the run's own (`common::owned_name`,
  `common::username`, and `common::owned_login` for the account a test signs
  in as, which replaced about 120 fixed sign-in accounts in 20 files), or a
  `SiteLock` per fixture whose fixed ids are the point.
- Unguarded network-wide state: a named `SiteLock` (most through
  `common::USER_REGISTRATION` and `ai_settings`). A fixture plugin's
  `plugin_status` row is under `SiteLock("plugin:<name>")`: the app build
  that installs and loads it holds it alone, and a test's switch-off holds it
  shared, so neither copy switches the plugin off between the other's
  install and load. Two copies' timer schedulers over one plugin's timers
  take turns (`timers:trovato_scheduled_publishing`).
- State left by another target: through the writers and the fixture's
  shared `language_prefix_default` turn; `scheduled_publishing_form_test` now
  removes the scheduled items it seeds, which had pushed
  `scheduled_publishing_page_test`'s own rows off the Scheduled page.
- Pattern cleanup or count: exact names, or a `SiteLock` around the sweep.
- Connections run out: each app's and fork's pool closed, smaller private
  pools.
- Counts disturbed: a `SiteLock` around the counted section;
  `group_test`'s counting test holds `group_test_counts` alone and the rest of
  the file holds it shared.
- Whole-network page size: `common::GRID_BODY_CAP`, and a narrowed listing
  in `bulk_action_test`.
- Shared rate-limit bucket: an address or account per test. Two buckets
  belong to a plugin, not a caller (`mail`, `plugin:trovato_contact` and
  `plugin:test_plugin_api`, 100 an hour for the whole network): twenty gate
  runs of both copies send more than that, so `contact_form_test` and
  `plugin_mail_test` empty their plugin's bucket before each send, in their
  `site_mail` turn. `session_management_test`'s password change counts
  against the account, so that account is now its own.
- Fixed Redis database: the one row.

In the shared fixture (`crates/kernel-test-common/src`):

- `run_test` installs the TLS crypto provider before each test, so a test
  that builds a client before any app has started does not panic.
- `common::USER_REGISTRATION`, one `SiteLock("user_registration")` every
  writer of the registration mode takes.
- `common::GRID_BODY_CAP`, 64 MiB, the read cap for pages that list the
  whole network.
- `common::owned_login`, an account named for a prefix and the call alone,
  signed in and removed when the test ends.
- `TestApp` builds its `AppState` holding `SiteLock("language_prefix_default")`
  shared, since the state snapshots that setting.
- `SiteLock::hold_shared_while`, the shared form of `hold_while`, which
  records its shared hold so a nested exclusive request is refused rather
  than deadlocked.
- The performance site claims one of Redis databases 13, 14 and 15 per
  process and links its plugins in a directory per process.
- The search index fixture's pool is 2 connections, not 4.

A `SiteLock` and `common::hold_across_processes` of the same name in one test
wait on each other forever: both take the same advisory lock, on two
connections. `item_render_parity_test` had both after a merge and hung; it
keeps main's `hold_across_processes` alone.

## Two at once, locally

Every kernel integration target that reaches the shared database (426) ran
two processes at once on one database, Redis and temporary directory,
shuffled, four test threads each, on a database holding earlier runs' rows:
one full pass, then 20 runs of each target changed after it, and after the
last merge of main one more pass of the 53 targets it touched and 20 runs of
the five it added. The rows above give each target's count. The one full pass left five failing targets; two
were caused by a third and fourth process the local runs added, the other
three are fixed above. A full selection of 20 runs is the gate's to make.

`access_agreement_test` is not confirmed here: the PostgreSQL server of the
machine that ran these checks restarted under it, alone as well as two at
once, and its connections dropped ("expected to read 5 bytes, got 0 bytes at
EOF"). It passed in the full pass, and it takes the network alone
(`access_agreement_every_item`).

`tokenizer_parity` stays out: it is not a collision.
