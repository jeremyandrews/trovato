#!/usr/bin/env bash
#
# Builds the WASM plugins the tests load and copies each one into
# plugins/<name>/<name>.wasm, where the integration tests look for it
# (`common::project_root().join("plugins")`). This list is the only place they
# are named: CI's Test, Coverage and Build jobs and scripts/pre-commit-check.sh
# all call this script. Before B235 each job kept its own copy of the list, a
# change that added two plugins to the Test job's copy left Coverage's behind,
# and Coverage failed on every push to main without a pull request ever showing
# it. scripts/ci-check-plugin-build-parity.sh fails a pull request whose
# workflow builds plugins any other way.
#
# A test that needs a new plugin: add it to PLUGINS below, and nowhere else.
#
# One plugin the tests load is not in this repository: ritrovo_importer, the
# external consumer crates/kernel/tests/ritrovo_paired_consumer_test.rs drives.
# Its compiled module used to be committed under plugins/ritrovo_importer/. It is
# built here instead, from a pinned commit of the public Ritrovo repository and
# a lockfile kept beside the test (Ritrovo does not commit one), and copied to
# plugins/ritrovo_importer/ with a BUILT_FROM file naming the commit and the
# module's sha256, which the test checks. It needs the network once per clean
# target directory. It is not in --list: that list is the in-tree plugins.
#
#   ./scripts/ci-build-plugins.sh          build and copy into plugins/
#   ./scripts/ci-build-plugins.sh --list   print the list, one per line
#
# The build is a plain `cargo build`, never under cargo-llvm-cov, so the
# artifacts land in the default target/wasm32-wasip1/release whatever target
# directory the coverage tool uses for the kernel. CARGO_TARGET_DIR is honoured
# if it is set.
set -euo pipefail

PLUGINS=(
  test_lifecycle_taps
  test_comment_taps
  trovato_block_editor
  trovato_blog
  trovato_page_builder
  trovato_search
  test_e2e_caller
  test_e2e_callee
  test_e2e_bystander
  test_e2e_nocaps
  test_ai_background
  trovato_field_access_ref
  trovato_field_kind_ref
  trovato_recovery_ref
  test_recovery_bystander
  test_queue_result
  test_queue_worker
  test_queue_owner
  test_queue_sender
  test_item_writer
  test_item_taps
  test_site_queries
  test_item_deny
  test_item_access_facts
  test_item_grant
  test_item_background
  test_search_enqueue
  trovato_scheduled_publishing
  test_members
  test_menu_entries
  test_main_entries
  test_item_tabs
  test_page_builder_components
  trovato_display_example
  test_display_refusals
  test_view_output
  test_multipart_echo
  trovato_record_ref
  trovato_content_locking
  trovato_audit_log
  trovato_spam
  trovato_webhooks
  trovato_series
  test_plugin_api
  test_assistant_scope
  trovato_book
  trovato_contact
  trovato_oidc_login
  trovato_ai
  test_form_taps
  test_form_taps_b
  test_route_share_a
  test_route_share_b
  test_user_export
  test_user_export_bad
  test_owned_vocabulary
  trovato_cdn_purge_http
  trovato_cdn_purge_cloudflare
  test_timer
  trovato_groups
  trovato_mail_postmark
  trovato_geo_nominatim
  test_geo_caller
  test_geo_provider
  test_doc_convert
  trovato_doc_ingest
  test_file_scan
  test_file_scan_hash
  test_mail_slot_faulty
  test_site_tables
  test_page_cache
  test_text_translate
  test_human_check
  trovato_message_twilio
  test_message_send
  trovato_categories
  trovato_comments
  trovato_config_translation
  trovato_content_translation
  trovato_image_styles
  trovato_locale
  trovato_media
  trovato_oauth2
  trovato_redirects
  trovato_seo
  trovato_webhooks
  trovato_semantic
  trovato_captcha
)

if [ "${1:-}" = "--list" ]; then
  printf '%s\n' "${PLUGINS[@]}"
  exit 0
fi
if [ $# -ne 0 ]; then
  echo "usage: $0 [--list]" >&2
  exit 2
fi

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

args=()
for name in "${PLUGINS[@]}"; do
  args+=(-p "$name")
done
cargo build "${args[@]}" --target wasm32-wasip1 --release

out="${CARGO_TARGET_DIR:-target}/wasm32-wasip1/release"
for name in "${PLUGINS[@]}"; do
  mkdir -p "plugins/$name"
  cp "$out/$name.wasm" "plugins/$name/"
done
echo "built and copied ${#PLUGINS[@]} plugins into plugins/"

# The external paired consumer. Keep RITROVO_COMMIT in step with RITROVO_COMMIT
# in crates/kernel/tests/ritrovo_paired_consumer_test.rs, which asserts it.
RITROVO_REPO=https://github.com/jeremyandrews/ritrovo.git
RITROVO_COMMIT=8e72d373c4c606ddb4c00ebb51d6c75e34aa37bd
RITROVO_LOCK="$ROOT/crates/kernel/tests/fixtures/ritrovo-importer/Cargo.lock"
src="${CARGO_TARGET_DIR:-$ROOT/target}/ritrovo-importer-src"
if [ "$(git -C "$src" rev-parse HEAD 2>/dev/null)" != "$RITROVO_COMMIT" ]; then
  rm -rf "$src"
  mkdir -p "$src"
  git -C "$src" init -q
  git -C "$src" fetch -q --depth 1 "$RITROVO_REPO" "$RITROVO_COMMIT"
  git -C "$src" checkout -q FETCH_HEAD
fi
cp "$RITROVO_LOCK" "$src/Cargo.lock"
# Its own target directory, so its workspace and this one never share artifacts.
CARGO_TARGET_DIR="$src/target" cargo build --manifest-path "$src/Cargo.toml" \
  --locked -p ritrovo_importer --target wasm32-wasip1 --release
mkdir -p plugins/ritrovo_importer
cp "$src/target/wasm32-wasip1/release/ritrovo_importer.wasm" plugins/ritrovo_importer/
sum=$(sha256sum plugins/ritrovo_importer/ritrovo_importer.wasm 2>/dev/null \
  || shasum -a 256 plugins/ritrovo_importer/ritrovo_importer.wasm)
printf 'commit %s\nsha256 %s\n' "$RITROVO_COMMIT" "${sum%% *}" \
  > plugins/ritrovo_importer/BUILT_FROM
echo "built ritrovo_importer from Ritrovo $RITROVO_COMMIT into plugins/ritrovo_importer/"
