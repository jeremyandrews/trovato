# B602: before the fix

The failure is CI run 49012543490, job "Test (shard 3/4)", on the branch of
B575i (head `76d1f534`), whose raised `cache_test` weight had moved targets
between shards. That shard ran 108 targets, two passes against one database.
`admin_i18n_test` passed in pass 1 and failed in pass 2:

```
admin_i18n_test::every_admin_page_passes_all_its_interface_text_through_the_translation_function
panicked at crates/kernel/tests/admin_i18n_test.rs:352:9:
1 of 117 admin page types print text that never passed through t():
/admin/reports/log (Site log, Reports, Trovato)
    =false
    =true
```

In the same pass,
`every_front_end_page_passes_all_its_interface_text_through_the_translation_function`
failed with `http::Error(InvalidUri(TooLong))` at line 47: a front-end link
that grows with each hop. That half was already fixed on `main` by #607
(B597b), which caps a followed link at 2048 bytes; it is not this change.

The targets that ran before `admin_i18n_test` in pass 2 were the whole shard
(pass 1), in this order: `trovato-mcp ai_switch_test`, `trovato-mcp
stage_tools_test`, then the 106 kernel targets alphabetically, among them
`text_translate_slot_test`, the leaker (see `b602-causes.md`). The full list is
in the job log; three of its targets no longer exist on `main`
(`ai_switch_test` and `stage_tools_test` went with the MCP crate in #603,
`vector_store_test` with #605).

## Leaker then reader, 20 times

On the Mac Studio, 2026-12-14, at `origin/main` 0e1ad0e1, against a private
`postgres:16` and `redis:7`, one database for all runs. One iteration:
delete any AI switch row the leaker wrote (so the iterations are
independent), run the leaker
`text_translate_slot_test::the_ai_switch_hides_the_built_in_action_and_stops_the_call`,
count the rows it left, then run the reader
`admin_i18n_test::every_admin_page_passes_all_its_interface_text_through_the_translation_function`.
Never stopping at a failure. The leaker "as at 76d1f534" is `main`'s test with
the cleanup #607 added removed, which is the test as it ran in the failing
job; the templates are `main`'s.

| Leaker | Runs | Rows left by the leaker each run | Reader failed | Reader's message |
| --- | --- | --- | --- | --- |
| as at 76d1f534 (no cleanup) | 20 | 2 | **20** | `=false`, `=true` on `/admin/reports/log`, every run |
| as on `main` (cleanup since #607) | 20 | 0 | 0 | |

So the leak alone decides the result, every time, and `main` hides it only
because the one known writer now cleans up: any other AI switch row on the
site log (a test killed before its cleanup ran, a long lived local database,
the next test that turns the switch) fails the reader the same way.

## Reproducing it

The leaker as at 76d1f534 is `main`'s
`crates/kernel/tests/text_translate_slot_test.rs` with the
`defer_cleanup` block that removes its `ai_switch` rows (the comment "The
switch writes a site log row for each change") deleted. Build that binary and
the reader with `cargo test -p trovato-kernel --test text_translate_slot_test
--test admin_i18n_test --no-run`, copy each aside, and run, with
`DATABASE_URL` and `REDIS_URL` set (a test binary run outside cargo also
needs `CARGO_MANIFEST_DIR`; set `TEMPLATES_DIR` to a copy of another
tree's templates to run one binary against them):

```sh
#!/usr/bin/env bash
# pair.sh N LEAKER_BIN READER_BIN: leaker then reader, N times, one
# database, never stopping at a failure.
set -u
export CARGO_MANIFEST_DIR="$PWD/crates/kernel"
n=$1; leaker=$2; reader=$3; fails=0
rows() { psql "$DATABASE_URL" -At -c "$1"; }
for i in $(seq 1 "$n"); do
  # Each iteration starts from no leaked switch rows.
  rows "DELETE FROM system_log WHERE log_type = 'ai_switch' AND context->>'changed_by' = 'b319 test'" > /dev/null
  (cd crates/kernel && "$leaker" --exact the_ai_switch_hides_the_built_in_action_and_stops_the_call) > leaker-$i.log 2>&1
  left=$(rows "SELECT count(*) FROM system_log WHERE log_type = 'ai_switch' AND context->>'changed_by' = 'b319 test'")
  (cd crates/kernel && "$reader" --exact every_admin_page_passes_all_its_interface_text_through_the_translation_function) > reader-$i.log 2>&1
  rc=$?
  [ $rc -ne 0 ] && fails=$((fails + 1))
  echo "$i rows_left=$left reader_rc=$rc $(grep -E '^ +=(false|true)$' reader-$i.log | tr -d ' ' | sort -u | tr '\n' ' ')"
done
echo "$fails of $n reader runs failed"
```

The shard's targets, in the order run 49012543490 listed and ran them
(`trovato-mcp ai_switch_test` and `stage_tools_test` first, then these
`trovato-kernel` targets):

access_administration_pages_test access_lean_differential_test
access_rules_test admin_edit_item_decision_test admin_i18n_test
admin_lists_scan_test admin_lists_structure_test admin_lists_test
admin_queue_dlq_test admin_sidebar_test admin_timers_test
admin_translation_test anonymous_write_access_test api_ai_assist_test
api_parity_test appearance_test background_item_api_test
blog_own_config_test comment_author_pages_test comment_site_template_test
config_import_test content_type_duplicate_field_test datetime_value_test
edge_cache_lean_differential_test edit_form_access_test error_page_test
feed_test field_access_group_roles_test field_access_seam_test
field_access_write_test file_field_reference_test
file_reference_import_test file_storage_conformance_test form_marker_test
forwarded_proto_hsts_test gather_builder_value_roundtrip_test
gather_current_item_test gather_language_test gather_list_filter_test
gather_relationship_bench_test gather_row_author_test
group_conversation_plan_test i18n_plural_catalogue_test
import_change_type_test import_delete_test import_groups_test
import_job_test import_security_events_test integration_test
item_comment_mode_test item_preview_test item_reference_access_test
item_reference_test language_admin_test language_navigation_test
listing_settings_test login_page_csp_test mail_admin_test
maintenance_mode_test media_alt_text_test media_listing_access_test
menu_admin_test owned_vocabulary_test pagefind_fragment_test
password_policy_test plugin_api_headers_test plugin_item_api_test
plugin_mail_rate_limit_test plugin_menu_callbacks_test
plugin_permissions_test plugin_queue_shared_test
plugin_write_clears_cache_test plugin_write_seam_test
rate_limit_page_bucket_test rate_limit_roles_test
record_gather_fixture_test redirect_account_routes_test redirect_query_test
registration_mode_test request_timing_test ritrovo_paired_consumer_test
scolta_contract_test search_endpoints_test search_plugin_access_test
search_result_url_test search_settings_test search_switches_test
security_event_atomicity_test session_management_test signup_link_test
stage_admin_test style_src_csp_test text_formats_test
text_translate_slot_test tile_search_form_test timer_bench_test
tls_connections_test tools_surface_guard_test translation_write_test
tutorial_test upload_limits_test user_data_coverage_test
user_directory_host_test user_write_cache_test vector_store_test
zero_downtime_test
