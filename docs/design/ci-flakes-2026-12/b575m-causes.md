# B575m: fixed paths under the system temporary directory

`e2e_invocation_test::caller_gate_rejects_undeclared_plugin_api_at_load` wrote
its plugin fixture to `std::env::temp_dir().join("trovato_e2e_bystander_gate")`,
loaded it and removed the directory. Two test processes on one machine (two
local shard lanes with their own target directories, a flake hunt, two
worktrees) share one temporary directory, so both wrote, read and removed the
same path. When one removed it between the other's write and its load, the
other failed with a load error that had nothing to do with the caller gate.
CI gives each shard a runner of its own, so CI never ran two copies at once.

The test was not alone. The inventory below is every place in the
workspace's Rust code (`crates/` and `plugins/`, test modules and test
targets) that names the system temporary directory, from

```sh
git ls-files 'crates/*.rs' 'plugins/*.rs' | xargs grep -nE 'temp_dir\(\)|"/tmp'
```

read statement by statement (the name is often built on the lines after
`temp_dir()`).

## Fixed paths, made unique by this change

Each now takes a `tempfile` directory of its own, removed when the test ends,
including when it panics. Assertions are unchanged.

| File | Fixed path | Written | Removed before |
| --- | --- | --- | --- |
| `crates/kernel/tests/e2e_invocation_test.rs` | `trovato_e2e_bystander_gate` | plugin manifest and `.wasm` | yes, after the load |
| `crates/kernel/tests/plugin_test.rs` (`missing_wasm_file_error`) | `trovato_test_plugin` | manifest | only when the test passed |
| `crates/kernel/tests/plugin_test.rs` (`invalid_info_toml_error`) | `trovato_test_invalid` | manifest | only when the test passed |
| `crates/kernel/tests/plugin_test.rs` (`unknown_tap_rejected`) | `trovato_test_unknown_tap` | manifest | only when the test passed |
| `crates/kernel/tests/plugin_test.rs` (`load_rejects_undeclared_host_import_with_declarative_error`) | `trovato_wasm1_undeclared_none`, `_empty` | manifest and module | only when the test passed |
| `crates/kernel/tests/plugin_test.rs` (`load_admits_declared_host_import`) | `trovato_wasm1_declared_ok` | manifest and module | only when the test passed |
| `crates/kernel/tests/plugin_blog_tables_test.rs` (`cli`) | the temporary directory itself, as the `trovato` command's working directory | nothing known, but the command could | not applicable |
| `crates/kernel/src/host/plugin_api.rs` (`runtime_with_fixture`) | `trovato_invoke_fixture_<name>` | manifest and module | never: left behind |
| `crates/kernel/src/tap/dispatcher.rs` (`load_wat_plugin`) | `trovato_wasm4_<name>` | manifest and module | yes, after the load |
| `crates/kernel/src/plugin/db_policy.rs` (two tests) | `trovato_db_policy_protected_claim`, `trovato_db_policy_derive` | migration files | only when the test passed |
| `crates/kernel/src/plugin/runtime.rs` | `trovato_plugins_definitely_absent` | removed, must not exist | not applicable |
| `crates/kernel/src/routes/static_files.rs` | `trovato_static_definitely_absent_dir` | removed, must not exist | not applicable |
| `crates/kernel/src/theme/engine.rs` | `trovato_tpl_definitely_absent_dir` | removed, must not exist | not applicable |

The three "definitely absent" tests removed a fixed path to be sure it did
not exist, so a second process could have its own copy removed under it, or
one could create it in between. They now name a child of a fresh `tempfile`
directory that is never created.

The fixture helpers in `plugin_api.rs` (`runtime_with_fixture`) and
`dispatcher.rs` (`load_wat_plugin`) take a name per fixture, and every caller
passes a different one, so they collided only across processes; the helper in
`plugin_api.rs` also never removed its directory.

## Unique already, left alone

A `Uuid` in the name (most integration tests, not listed one by one), or the
process id, alone or with a counter or the clock:

| File | Name | Why it is safe |
| --- | --- | --- |
| `crates/kernel/tests/plugin_blog_tables_test.rs` (`a_unique_key_that_only_includes_tenant_id_is_widened`) | `bg54_inc_<Uuid suffix>` | the table name, built with a `Uuid` on the line before; allow listed |
| `crates/kernel/tests/record_gather_projection_test.rs` | `recproj_import_<Uuid>_config` | `query_id` carries a `Uuid`; allow listed |
| `crates/kernel/src/config_storage/yaml.rs` | `trovato_test_<name>_<counter>_<pid>` | process id and a per process counter |
| `crates/kernel/tests/message_slot_test.rs`, `crates/kernel/tests/timer_plugin_test.rs` | process id | one test each |
| `crates/kernel/tests/plugin_test.rs` (`db_probe_state`) | process id and a sequence number | unique per call |
| `scratch_*root` helpers in `crates/kernel/src/plugin/runtime.rs`, `routes/static_files.rs`, `theme/engine.rs` and `crates/search-index` | process id and nanoseconds | unique per call |
| `crates/kernel/src/style_src_guard_tests.rs` (two tests) | `style_guard_<pid>`, `style_guard_allow_<pid>` | process id, one name per test, removed |
| `crates/kernel/tests/admin_shell_test.rs` | `b107_site_theme_<pid>` | process id, one test, removed |
| `crates/pagefind-harness/tests/tokenizer_parity.rs` | `b216-stress-<pid>` | process id, one test, removed |
| `crates/kernel-test-common/src/lib.rs` | `trovato-test-pagefind-<pid>` | process id; one directory per test process by design |

Two `"/tmp/..."` strings name no path on disk and are allow listed:
`LocalFileStorage::new("/tmp/uploads", ...)` in `crates/kernel/src/file/storage.rs`
only builds a public URL, and `files = ["/tmp/malicious.sql"]` in
`crates/kernel/src/plugin/info_parser.rs` is a manifest the parser must refuse.
The `/tmp` paths in `crates/kernel/tests/cluster_test.rs` are inside the
cluster's containers, each run's own.

Outside the scope of the check: `benchmarks/` (not tests;
`field-bench-saves-<db name>` and `tp6-cold-test-<pid>`).

## The guard

`scripts/test-temp-paths-check.sh` reads every tracked `.rs` file under
`crates/` and `plugins/` (and new ones not yet added), comments left out. It
accepts `std::env::temp_dir()` only where it is handed to a tempfile `*_in(...)`
call, or where the `.join(...)` calls after it carry a new `Uuid` or
`std::process::id()`: a Uuid elsewhere in the statement, `Uuid::nil()`, a
`"/tmp"`, `"/var/tmp"` or `"TMPDIR"` literal, `temp_dir` passed as a function
and a tempfile name with `rand_bytes(0)` all fail. It reads the code beside the
test modules too, since a unit test lives in the same file. A line that has to
stay is listed, with its reason, in `scripts/test-temp-paths-allowlist.txt`; an
entry that no longer matches fails too. It runs in the local gate
(`scripts/pre-commit-check.sh`) and in CI (the Unit tests job), and
`scripts/ci-scripts-test.sh` tests it.
