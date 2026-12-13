#!/usr/bin/env python3
"""Tests of the flake gate (scripts/flake_gate.py) and the flake lint
(scripts/flake_lint.py), against made-up repositories and a fake test binary:
no build, no database.

    python3 scripts/flake_gate_test.py
"""

from __future__ import annotations

import contextlib
import io
import os
import stat
import subprocess
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import flake_gate as g  # noqa: E402


def sh(cwd: Path, *args: str) -> None:
    subprocess.run(args, cwd=cwd, check=True, capture_output=True)


class LexerTest(unittest.TestCase):
    def test_braces_in_literals_and_comments_are_blanked(self) -> None:
        src = 'let a = "{"; // }\n/* { /* } */ */ let b = r#"}"#; let c = \'{\'; let d: &\'a str = "";'
        code = g.code_only(src)
        self.assertEqual(code.count("{"), 0)
        self.assertEqual(code.count("}"), 0)
        self.assertEqual(code.count("\n"), 1)
        self.assertIn("'a str", code)

    def test_keep_strings_keeps_literals(self) -> None:
        self.assertIn('"TROVATO_X"', g.code_only('f("TROVATO_X") // no', keep_strings=True))

    def test_items_and_test_spans(self) -> None:
        src = textwrap.dedent('''\
            fn helper() -> String {
                "}".to_string()
            }

            /// Docs.
            #[tokio::test(
                flavor = "multi_thread"
            )]
            async fn first() {
                let s = format!("{}", 1);
            }

            #[test]
            #[ignore]
            fn second() {}

            #[cfg(test)]
            mod tests {
                #[test_log::test]
                fn third() {}
            }
            ''')
        items = {i.name: i for i in g.parse_items(src)}
        self.assertFalse(items["helper"].is_test)
        self.assertEqual((items["helper"].start_line, items["helper"].end_line), (1, 3))
        self.assertTrue(items["first"].is_test)
        self.assertEqual((items["first"].start_line, items["first"].end_line), (6, 11))
        self.assertTrue(items["second"].is_test and items["second"].ignored)
        self.assertTrue(items["tests"].cfg_test)
        self.assertTrue(items["third"].is_test)


WORKSPACE = textwrap.dedent('''\
    [workspace]
    members = ["crates/kernel", "crates/kernel-test-common"]
    exclude = ["crates/harness"]
    ''')


class SelectionTest(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        r = self.root
        (r / "crates/kernel/tests/common").mkdir(parents=True)
        (r / "crates/kernel/src").mkdir(parents=True)
        (r / "crates/kernel-test-common/src").mkdir(parents=True)
        (r / "crates/kernel/tests/fixtures").mkdir(parents=True)
        (r / "crates/kernel/tests/fixtures/cases.json").write_text("[]\n")
        (r / "crates/harness/tests").mkdir(parents=True)
        (r / "crates/harness/Cargo.toml").write_text('[workspace]\n\n[package]\nname = "harness"\n')
        (r / "crates/harness/tests/h_test.rs").write_text("#[test]\nfn h() {\n    assert!(true);\n}\n")
        (r / "plugins/test_probe/src").mkdir(parents=True)
        (r / "plugins/test_probe/src/lib.rs").write_text("pub fn tap() {}\n")
        (r / "crates/kernel/tests/fixtures/config-set").mkdir(parents=True)
        (r / "crates/kernel/tests/fixtures/config-set/a.yml").write_text("a: 1\n")
        (r / "crates/kernel/tests/guide").mkdir(parents=True)
        self.write("crates/kernel/tests/guide/mod.rs", '''\
            pub fn guide_helper() -> u32 {
                1
            }

            #[test]
            fn g1() {
                assert_eq!(guide_helper(), 1);
            }
            ''')
        self.write("crates/kernel/tests/gamma_test.rs", '''\
            mod guide;

            #[test]
            fn loads_the_set() {
                let json = r#"
                    {"a": 1}
                "#;
                load_dir("tests/fixtures/config-set", json);
            }
            ''')
        self.write("crates/kernel/src/lib.rs", '''\
            pub mod plan;
            pub mod thing;
            #[cfg(test)]
            mod test_log;
            ''')
        self.write("crates/kernel/src/test_log.rs", '''\
            pub fn capture() -> u32 {
                1
            }
            ''')
        self.write("crates/kernel/src/plan.rs", '''\
            pub fn plan() {}

            #[cfg(test)]
            #[path = "plan_tests.rs"]
            mod tests;
            ''')
        self.write("crates/kernel/src/plan_tests.rs", '''\
            #[test]
            fn p1() {
                assert!(true);
            }
            ''')
        (r / "Cargo.toml").write_text(WORKSPACE)
        (r / "crates/kernel/Cargo.toml").write_text('[package]\nname = "trovato-kernel"\n')
        (r / "crates/kernel-test-common/Cargo.toml").write_text('[package]\nname = "trovato-kernel-test-common"\n')
        (r / "crates/kernel-test-common/src/lib.rs").write_text(textwrap.dedent('''\
            /// Docs.
            pub fn shared_helper() -> u32 {
                inner_machinery()
            }

            fn inner_machinery() -> u32 {
                1
            }

            pub fn other_helper() -> u32 {
                2
            }
            '''))
        self.write("crates/kernel/tests/alpha_test.rs", '''\
            mod common;

            fn local_helper() -> u32 {
                1
            }

            #[test]
            fn one() {
                assert_eq!(local_helper(), 1);
            }

            #[test]
            fn two() {
                // a comment
                assert_eq!(2, 2);
            }
            ''')
        self.write("crates/kernel/tests/beta_test.rs", '''\
            #[test]
            fn uses_it() {
                assert_eq!(common::shared_helper(), 1);
                let _ = include_str!("fixtures/cases.json");
                load_plugin("test_probe");
            }
            ''')
        self.write("crates/kernel/src/thing.rs", '''\
            pub fn production() -> u32 {
                1
            }

            #[cfg(test)]
            mod tests {
                fn fixture() -> u32 {
                    1
                }

                #[test]
                fn unit_one() {
                    assert_eq!(super::production(), fixture());
                    let _ = crate::test_log::capture();
                }
            }
            ''')
        sh(r, "git", "init", "-q", "-b", "main")
        sh(r, "git", "-c", "user.email=t@example.com", "-c", "user.name=t", "add", "-A")
        sh(r, "git", "-c", "user.email=t@example.com", "-c", "user.name=t", "commit", "-qm", "base")

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def write(self, path: str, text: str) -> None:
        (self.root / path).write_text(textwrap.dedent(text))

    def edit(self, path: str, old: str, new: str) -> None:
        p = self.root / path
        s = p.read_text()
        self.assertIn(old, s)
        p.write_text(s.replace(old, new, 1))

    def picks(self) -> set[tuple[str, str, str, str]]:
        picks, _ = g.select(self.root, "main")
        return {p.key() for p in picks}

    def test_nothing_changed_selects_nothing(self) -> None:
        self.assertEqual(self.picks(), set())

    def test_a_changed_test_selects_that_test(self) -> None:
        self.edit("crates/kernel/tests/alpha_test.rs", "assert_eq!(2, 2);", "assert_eq!(3, 3);")
        self.assertEqual(self.picks(), {("it", "trovato-kernel", "alpha_test", "two")})

    def test_a_deleted_line_in_a_test_selects_that_test(self) -> None:
        self.edit("crates/kernel/tests/alpha_test.rs", "    assert_eq!(2, 2);\n", "")
        self.assertEqual(self.picks(), {("it", "trovato-kernel", "alpha_test", "two")})

    def test_a_changed_attribute_selects_the_test(self) -> None:
        self.edit("crates/kernel/tests/alpha_test.rs", "#[test]\nfn one", "#[tokio::test]\nfn one")
        self.assertEqual(self.picks(), {("it", "trovato-kernel", "alpha_test", "one")})

    def test_a_comment_only_change_selects_nothing(self) -> None:
        self.edit("crates/kernel/tests/alpha_test.rs", "// a comment", "// another comment")
        self.assertEqual(self.picks(), set())

    def test_a_changed_helper_selects_the_whole_file(self) -> None:
        self.edit("crates/kernel/tests/alpha_test.rs", "    1\n}", "    1 + 0\n}")
        self.assertEqual(self.picks(), {("it", "trovato-kernel", "alpha_test", "*")})

    def test_a_new_test_file_selects_the_whole_file(self) -> None:
        self.write("crates/kernel/tests/gamma_test.rs", "mod common;\n#[test]\nfn g() {}\n")
        self.assertIn(("it", "trovato-kernel", "gamma_test", "*"), self.picks())

    def test_a_changed_shared_helper_selects_the_files_that_name_it(self) -> None:
        self.edit("crates/kernel-test-common/src/lib.rs", "    1\n", "    1 + 0\n")
        self.assertEqual(self.picks(), {("it", "trovato-kernel", "beta_test", "*")})

    def test_a_helper_nobody_names_selects_nothing(self) -> None:
        self.edit("crates/kernel-test-common/src/lib.rs", "    2\n", "    3\n")
        self.assertEqual(self.picks(), set())

    def test_a_helper_in_a_tests_subdirectory_is_shared(self) -> None:
        self.write("crates/kernel/tests/common/mod.rs", "pub fn local_helper() {}\n")
        self.assertEqual(self.picks(), {("it", "trovato-kernel", "alpha_test", "*")})

    def test_production_code_selects_nothing(self) -> None:
        self.edit("crates/kernel/src/thing.rs", "pub fn production() -> u32 {\n    1", "pub fn production() -> u32 {\n    2")
        self.assertEqual(self.picks(), set())

    def test_a_changed_unit_test_and_a_changed_unit_fixture(self) -> None:
        self.edit("crates/kernel/src/thing.rs", "assert_eq!(super::production(), fixture());",
                  "assert_eq!(fixture(), super::production());")
        self.assertEqual(self.picks(), {("unit", "trovato-kernel", "thing", "unit_one")})
        self.edit("crates/kernel/src/thing.rs", "        1\n    }", "        1 + 0\n    }")
        self.assertIn(("unit", "trovato-kernel", "thing", "*"), self.picks())

    def test_a_changed_fixture_file_selects_the_files_that_name_it(self) -> None:
        (self.root / "crates/kernel/tests/fixtures/cases.json").write_text("[1]\n")
        self.assertEqual(self.picks(), {("it", "trovato-kernel", "beta_test", "*")})

    def test_a_changed_test_plugin_selects_the_files_that_name_it(self) -> None:
        (self.root / "plugins/test_probe/src/lib.rs").write_text("pub fn tap() { let _ = 1; }\n")
        self.assertEqual(self.picks(), {("it", "trovato-kernel", "beta_test", "*")})

    def test_a_test_in_an_excluded_workspace_is_selected(self) -> None:
        self.edit("crates/harness/tests/h_test.rs", "assert!(true);", "assert!(!false);")
        self.assertEqual(self.picks(), {("it", "harness", "h_test", "h")})

    def test_a_helper_only_reached_through_another_selects_its_users(self) -> None:
        self.edit("crates/kernel-test-common/src/lib.rs", "fn inner_machinery() -> u32 {\n    1", "fn inner_machinery() -> u32 {\n    1 + 0")
        self.assertEqual(self.picks(), {("it", "trovato-kernel", "beta_test", "*")})

    def test_a_test_in_a_module_a_target_includes_is_that_targets(self) -> None:
        self.edit("crates/kernel/tests/guide/mod.rs", "assert_eq!(guide_helper(), 1);", "assert_eq!(guide_helper(), 1 + 0);")
        self.assertEqual(self.picks(), {("it", "trovato-kernel", "gamma_test", "g1")})
        self.edit("crates/kernel/tests/guide/mod.rs", "    1\n}", "    2 - 1\n}")
        self.assertIn(("it", "trovato-kernel", "gamma_test", "*"), self.picks())

    def test_a_line_of_a_multi_line_string_in_a_test_is_a_change(self) -> None:
        self.edit("crates/kernel/tests/gamma_test.rs", '{"a": 1}', '{"a": 2}')
        self.assertEqual(self.picks(), {("it", "trovato-kernel", "gamma_test", "loads_the_set")})

    def test_a_file_in_a_fixture_directory_selects_the_files_that_name_the_directory(self) -> None:
        (self.root / "crates/kernel/tests/fixtures/config-set/a.yml").write_text("a: 2\n")
        self.assertEqual(self.picks(), {("it", "trovato-kernel", "gamma_test", "*")})

    def test_a_cfg_test_helper_module_selects_the_unit_tests_that_use_it(self) -> None:
        self.edit("crates/kernel/src/test_log.rs", "    1\n", "    1 + 0\n")
        picks = self.picks()
        self.assertIn(("unit", "trovato-kernel", "thing", "*"), picks)
        self.assertNotIn("plan::tests", {p[2] for p in picks})

    def test_a_path_declared_test_module_has_its_declared_module_path(self) -> None:
        self.edit("crates/kernel/src/plan_tests.rs", "assert!(true);", "assert!(!false);")
        self.assertEqual(self.picks(), {("unit", "trovato-kernel", "plan::tests", "p1")})

    def test_uncommitted_and_untracked_changes_count(self) -> None:
        self.write("crates/kernel/tests/delta_test.rs", "#[test]\nfn d() {}\n")
        self.assertEqual(self.picks(), {("it", "trovato-kernel", "delta_test", "d")})


FAKE_BINARY = textwrap.dedent('''\
    #!/usr/bin/env python3
    # A libtest stand in: runs the names after --exact, fails `flaky` when the
    # shuffle seed is FAIL_SEED, reports one test fewer when SHORT is set.
    import os, sys
    args = sys.argv[1:]
    if args[:1] == ["--list"]:
        if "--ignored" in args:
            print("ignored_one: test")
        else:
            for n in os.environ["FAKE_TESTS"].split(","):
                print(n + ": test")
        sys.exit(0)
    names = []
    for a in args[1:]:
        if a.startswith("-"):
            break
        names.append(a)
    seed = [a for a in args if a.startswith("--shuffle-seed=")][0].split("=")[1]
    with open(os.environ["FAKE_LOG"], "a") as f:
        for n in names:
            f.write(n + " " + seed + "\\n")
    failed = [n for n in names if n == "flaky" and seed == os.environ.get("FAIL_SEED")]
    ran = len(names) - (1 if os.environ.get("SHORT") else 0)
    print(f"running {ran} tests")
    for n in names[:ran]:
        print(f"test {n} ... {'FAILED' if n in failed else 'ok'}")
    print(f"test result: {'FAILED' if failed else 'ok'}. {ran - len(failed)} passed; {len(failed)} failed; 0 ignored; 0 measured; 0 filtered out")
    sys.exit(101 if failed else 0)
    ''')


class RunTest(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        d = Path(self.tmp.name)
        self.exe = d / "fake"
        self.exe.write_text(FAKE_BINARY)
        self.exe.chmod(self.exe.stat().st_mode | stat.S_IEXEC)
        self.log = d / "log"
        self.env = {"FAKE_LOG": str(self.log), "FLAKE_GATE_LOGS": str(d / "logs"),
                    "FAKE_TESTS": "flaky,steady,ignored_one"}
        self.saved = {k: os.environ.get(k) for k in [*self.env, "FAIL_SEED", "SHORT"]}
        os.environ.update(self.env)
        os.environ.pop("FAIL_SEED", None)
        os.environ.pop("SHORT", None)

    def tearDown(self) -> None:
        for k, v in self.saved.items():
            if v is None:
                os.environ.pop(k, None)
            else:
                os.environ[k] = v
        self.tmp.cleanup()

    def unit(self, selected: list[str], neighbours: list[str] = ()) -> g.Unit:
        return g.Unit("pkg target", g.Binary(str(self.exe), self.tmp.name, ""), selected, list(neighbours))

    def gate(self, units: list[g.Unit], seed: int = 1000) -> tuple[int, str]:
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            rc = g.run_gate(units, seed, 4)
        return rc, out.getvalue()

    def counts(self) -> dict[str, int]:
        c: dict[str, int] = {}
        for line in self.log.read_text().splitlines():
            n = line.split()[0]
            c[n] = c.get(n, 0) + 1
        return c

    def test_every_selected_test_runs_twenty_times_in_each_lane(self) -> None:
        rc, out = self.gate([self.unit(["flaky"], ["steady"])])
        self.assertEqual(rc, 0, out)
        self.assertEqual(self.counts(), {"flaky": 2 * g.RUNS, "steady": 2 * g.RUNS})
        seeds = {line.split()[1] for line in self.log.read_text().splitlines()}
        self.assertEqual(len(seeds), 2 * g.RUNS, "a seed of its own for each lane and run")

    def test_one_failure_fails_the_gate_and_names_run_lane_and_seed(self) -> None:
        os.environ["FAIL_SEED"] = str(1000 + 2 * 6 + 1)  # run 7, lane B
        rc, out = self.gate([self.unit(["flaky"], ["steady"])])
        self.assertEqual(rc, 1)
        self.assertIn("flaky failed (selected) in run 7 of 20, lane B, seed 1013 (base seed 1000)", out)
        self.assertIn("FLAKE_GATE_SEED=1000", out)
        self.assertEqual(self.counts()["flaky"], 2 * 7, "stops after the run that failed")

    def test_a_process_that_ran_fewer_tests_than_asked_fails(self) -> None:
        os.environ["SHORT"] = "1"
        rc, out = self.gate([self.unit(["flaky", "steady"])])
        self.assertEqual(rc, 1)
        self.assertIn("1 of 2 tests reported", out)

    def test_a_large_selection_samples_and_never_runs_a_test_zero_times(self) -> None:
        names = [f"t{i:02d}" for i in range(g.SAMPLE_CAP + 5)]
        rc, out = self.gate([self.unit(names)])
        self.assertEqual(rc, 0, out)
        c = self.counts()
        self.assertEqual(set(c), set(names))
        full = [n for n in names if c[n] == 2 * g.RUNS]
        reduced = [n for n in names if c[n] == 2 * g.REDUCED_RUNS]
        self.assertEqual((len(full), len(reduced)), (g.SAMPLE_CAP, 5))
        self.assertIn("the sample:", out)

    def test_the_counts_are_constants(self) -> None:
        self.assertEqual((g.RUNS, g.REDUCED_RUNS), (20, 5))
        self.assertGreater(g.REDUCED_RUNS, 0)

    def test_a_listed_ignored_test_is_known_as_ignored(self) -> None:
        listed = g.list_tests(g.Binary(str(self.exe), self.tmp.name, ""))
        self.assertIn(("ignored_one", True), listed)
        self.assertIn(("flaky", False), listed)


class LintTest(unittest.TestCase):
    def lint(self, files: dict[str, str], allow: str = "") -> tuple[int, str]:
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            (root / "scripts").mkdir()
            for name in ("flake_lint.py", "flake_gate.py"):
                (root / "scripts" / name).write_text((HERE / name).read_text())
            (root / "scripts" / "flake-lint-allowlist.txt").write_text(allow)
            for path, text in files.items():
                (root / path).parent.mkdir(parents=True, exist_ok=True)
                (root / path).write_text(textwrap.dedent(text))
            (root / "crates").mkdir(exist_ok=True)
            p = subprocess.run([sys.executable, str(root / "scripts" / "flake_lint.py")], capture_output=True, text=True)
            return p.returncode, p.stdout + p.stderr

    def test_a_skip_without_a_switch_fails(self) -> None:
        rc, out = self.lint({"crates/k/tests/a_test.rs": '''\
            #[test]
            fn t() {
                if std::env::var("X").is_err() {
                    eprintln!("skipping: no X");
                    return;
                }
            }
            '''})
        self.assertEqual(rc, 1, out)
        self.assertIn("a skip with no requirement switch", out)

    def test_a_skip_with_a_switch_or_a_requiring_helper_passes(self) -> None:
        rc, out = self.lint({
            "crates/k/tests/a_test.rs": '''\
                #[test]
                fn t() {
                    if !found() {
                        assert!(std::env::var_os("TROVATO_REQUIRE_X").is_none(), "X is required");
                        println!("SKIPPED: no X");
                        return;
                    }
                }
                #[test]
                fn u() {
                    if !probe() {
                        println!("skipped");
                        return;
                    }
                }
                ''',
            "crates/kernel-test-common/src/lib.rs": '''\
                pub const REQUIRE_X_ENV: &str = "TROVATO_TEST_REQUIRE_X";
                pub fn probe() -> bool {
                    let required = std::env::var(REQUIRE_X_ENV).is_ok();
                    let ok = query("SELECT 1 FROM pg_extension WHERE extname = 'x'");
                    assert!(ok || !required);
                    ok
                }
                ''',
        })
        self.assertEqual(rc, 0, out)

    def test_a_method_or_another_files_helper_named_like_a_requiring_one_does_not_count(self) -> None:
        rc, out = self.lint({
            "crates/k/tests/b_test.rs": '''\
                fn store() { let _ = std::env::var_os("CI"); }
                ''',
            "crates/k/tests/a_test.rs": '''\
                #[test]
                fn t() {
                    flag.store(true);
                    if !found() {
                        println!("skipping");
                        return;
                    }
                    store();
                }
                ''',
        })
        self.assertEqual(rc, 1, out)

    def test_an_extension_probe_in_a_test_fails(self) -> None:
        rc, out = self.lint({"crates/k/tests/a_test.rs": '''\
            async fn t(db: &Pool) {
                let has: bool = q("SELECT EXISTS(SELECT 1 FROM pg_extension WHERE extname = 'vector')");
                if !has { return; }
            }
            '''})
        self.assertEqual(rc, 1, out)
        self.assertIn("an extension probe", out)

    def test_fixed_temporary_paths_fail_and_unique_ones_pass(self) -> None:
        rc, out = self.lint({"crates/k/src/lib.rs": '''\
            fn a() { let d = std::env::temp_dir().join("fixed"); }
            fn b() {
                let d = std::env::temp_dir()
                    .join("fixed_on_the_next_line");
            }
            fn c() { let p = "/tmp/fixed"; }
            fn ok() { let d = std::env::temp_dir().join(format!("x-{}", id())); }
            fn ok2() { let d = tempfile::tempdir().unwrap(); }
            '''})
        self.assertEqual(rc, 1, out)
        self.assertEqual(out.count("::error"), 3, out)

    def test_an_allowlisted_line_passes_and_a_stale_entry_is_a_note(self) -> None:
        rc, out = self.lint(
            {"crates/k/src/lib.rs": 'fn a() { let d = std::env::temp_dir().join("fixed"); }\n'},
            'crates/k/src/lib.rs|join("fixed") # a reason\ncrates/k/src/gone.rs|x # gone\n',
        )
        self.assertEqual(rc, 0, out)
        self.assertIn("matches nothing now", out)


if __name__ == "__main__":
    unittest.main(verbosity=1)
