#!/usr/bin/env python3
"""The flake lint: the two flake causes a reading of the source can see.

    ./scripts/flake-lint.sh

1. A test that skips when a service or extension is missing, where CI would
   then report green for a test that never ran (B575k: pgvector was absent
   from CI's database, so its tests skipped there and failed locally). Each
   skip site, a `print!`, `println!`, `eprint!` or `eprintln!` whose message
   says "skip", must sit in a function that names a requirement switch: an
   environment variable `TROVATO_..._REQUIRE...` or `..._REQUIRE_...`, a
   `REQUIRE_..._ENV` constant, a check of `CI`, or a call to a helper that
   names one itself (`common::semantic::pgvector_available` is one). CI sets
   the switch, so there the skip is a failure. And a probe for a PostgreSQL
   extension (`pg_extension`, `pg_available_extensions`, `CREATE EXTENSION`,
   `typname = 'vector'`) in test code must be in such a function too, so a
   test cannot find an extension missing and return quietly.

2. A fixed path under the system temporary directory: `temp_dir()` (or
   `TMPDIR`) joined with a string literal alone, directly or through a
   `let` binding of `temp_dir()`, or a `"/tmp/..."`,
   `"/var/tmp/..."` or `"/private/tmp/..."` literal. Two processes on one
   machine share that directory, so one removes what the other is using.
   `tempfile::tempdir()` gives a test a directory of its own.

Scope: every `.rs` file under crates/ and plugins/ (check 1: test files, the
shared test helpers, `#[cfg(test)]` modules and the files a parent declares
as one). A line that must stay is
listed in scripts/flake-lint-allowlist.txt as `<path>|<text on the line> #
reason`; an entry that matches nothing is reported, not failed, so a fix
merged elsewhere never turns this red. Exit 1 on a finding, 0 otherwise.
docs/testing-ci.md, "Tests that never flake", has the rules behind both.
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from flake_gate import _declared_test_module, code_only, parse_items  # noqa: E402

REQUIRE_SWITCH = re.compile(
    r"\bTROVATO_[A-Z0-9_]*REQUIRE[A-Z0-9_]*\b|\b[A-Z0-9_]*_REQUIRE_[A-Z0-9_]*\b|\bREQUIRE_[A-Z0-9_]*_ENV\b"
    r"|\bvar(?:_os)?\s*\(\s*\"CI\"\s*\)"
)
PRINT_SKIP = re.compile(r"\b(?:e?print(?:ln)?)!\s*\(\s*\"[^\"]*skip", re.I)
EXTENSION_PROBE = re.compile(
    r"pg_extension|pg_available_extensions|CREATE\s+EXTENSION|typname\s*=\s*'vector'", re.I
)
TEMP_JOIN = re.compile(
    r"(?:temp_dir\s*\(\s*\)|var(?:_os)?\s*\(\s*\"TMPDIR\"\s*\)[^;]*?)\s*(?:\.\s*(?:expect|unwrap|unwrap_or_default)\s*\([^()]*\)\s*)*"
    r"\.\s*join\s*\(\s*\"[^\"{}]*\"\s*\)"
)
TMP_LITERAL = re.compile(r"\"(?:/private)?/(?:var/)?tmp/[^\"]*\"")
# The same, in two statements: `let root = std::env::temp_dir();` and later
# `root.join("fixed")`.
TEMP_BIND = re.compile(
    r"\blet\s+(?:mut\s+)?([a-z_][A-Za-z0-9_]*)\s*(?::[^=;]*)?=\s*(?:[A-Za-z_]\w*\s*::\s*)*temp_dir\s*\(\s*\)\s*;"
)


def bound_temp_joins(code: str) -> list[int]:
    """Offsets of `<name>.join("literal")` after `let <name> = temp_dir();`."""
    out = []
    for b in TEMP_BIND.finditer(code):
        use = re.compile(r"(?<![.\w])" + re.escape(b.group(1)) + r"\s*\.\s*join\s*\(\s*\"[^\"{}]*\"\s*\)")
        out.extend(m.start() for m in use.finditer(code, b.end()))
    return out


def test_scope(root: Path, path: str) -> bool:
    """Whether the whole file is test code: under a `tests/` directory, a
    shared test helper, a `src/` file named as tests, or one its parent
    declares under `#[cfg(test)]` (also by `#[path]`)."""
    if "/tests/" in path or path.startswith(("crates/kernel-test-common/", "crates/test-utils/")):
        return True
    if re.search(r"/src/(?:.*/)?(?:tests|[a-z0-9_]+_tests?)\.rs$", path):
        return True
    cfg_file, _ = _declared_test_module(root, path)
    return cfg_file


def load_allowlist(root: Path) -> list[tuple[str, str, str]]:
    out = []
    f = root / "scripts" / "flake-lint-allowlist.txt"
    if not f.is_file():
        return out
    for line in f.read_text().splitlines():
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        entry, _, reason = line.partition(" # ")
        path, _, text = entry.partition("|")
        if not reason.strip() or not text:
            print(f"::error::flake lint: allowlist line needs `<path>|<text> # reason`: {line}")
            sys.exit(2)
        out.append((path.strip(), text.strip(), reason.strip()))
    return out


def main() -> int:
    root = Path(__file__).resolve().parent.parent
    files = sorted(
        p for d in ("crates", "plugins") for p in (root / d).rglob("*.rs")
        if "/target/" not in p.as_posix()
    )
    sources = {}
    for p in files:
        rel = p.relative_to(root).as_posix()
        sources[rel] = p.read_text(encoding="utf-8", errors="replace")

    # Helpers that name a requirement switch themselves: calling one counts.
    # A shared test helper's (crates/kernel-test-common, crates/test-utils)
    # from any file, any other file's only from that file; a call, never a
    # method call (`flag.store(..)` is not a helper named `store`).
    requiring: set[str] = set()
    requiring_local: dict[str, set[str]] = {}
    parsed = {}
    for rel, src in sources.items():
        code = code_only(src, keep_strings=True)
        # Items only where a check needs them: parsing every file is slow.
        need = REQUIRE_SWITCH.search(code) or PRINT_SKIP.search(code) or EXTENSION_PROBE.search(code)
        parsed[rel] = (code, parse_items(src) if need else [])
        if not REQUIRE_SWITCH.search(code):
            continue
        lines = code.split("\n")
        for it in parsed[rel][1]:
            if it.kind == "fn" and REQUIRE_SWITCH.search("\n".join(lines[it.start_line - 1:it.end_line])):
                if rel.startswith(("crates/kernel-test-common/", "crates/test-utils/")):
                    requiring.add(it.name)
                else:
                    requiring_local.setdefault(rel, set()).add(it.name)

    def call_of(names: set[str]) -> re.Pattern[str] | None:
        if not names:
            return None
        return re.compile(r"(?<![.\w])(?:\w+::)*(" + "|".join(sorted(map(re.escape, names))) + r")\s*\(")

    findings: list[tuple[str, int, str, str]] = []
    for rel, src in sources.items():
        code, items = parsed[rel]
        lines = code.split("\n")
        raw = src.split("\n")
        cfg_test = [it for it in items if it.kind == "mod" and it.cfg_test]
        # Only a file with something to judge pays for the parent lookup.
        in_tests = bool(items) and test_scope(root, rel)
        helper_call = call_of(requiring | requiring_local.get(rel, set()))

        if not items and not TEMP_JOIN.search(code) and not TMP_LITERAL.search(code) and not TEMP_BIND.search(code):
            continue

        def is_test_code(n: int) -> bool:
            return in_tests or any(m.start_line <= n <= m.end_line for m in cfg_test)

        def requires(n: int) -> bool:
            fns = [it for it in items if it.kind == "fn" and it.start_line <= n <= it.end_line]
            if not fns:
                return False
            fn = min(fns, key=lambda it: it.end_line - it.start_line)
            body = "\n".join(lines[fn.start_line - 1:fn.end_line])
            return bool(REQUIRE_SWITCH.search(body) or (helper_call and helper_call.search(body)))

        for n, line in enumerate(lines, 1):
            if (PRINT_SKIP.search(line) or EXTENSION_PROBE.search(line)) and is_test_code(n) and not requires(n):
                what = "a skip" if PRINT_SKIP.search(line) else "an extension probe"
                findings.append((rel, n, raw[n - 1].strip(),
                                 f"{what} with no requirement switch: CI would report a test that never ran as green; "
                                 "fail when a TROVATO_..._REQUIRE... variable (set in CI) says the service must be there, "
                                 "or call a helper that does (common::semantic::pgvector_available)"))
        # Check 2, statement by statement: a `.join("...")` may be on the
        # line after `temp_dir()`.
        for m in TEMP_JOIN.finditer(code):
            n = code.count("\n", 0, m.start()) + 1
            findings.append((rel, n, raw[n - 1].strip(),
                             "a fixed path under the system temporary directory: two processes share it; "
                             "use tempfile::tempdir() for a directory of the test's own"))
        for off in bound_temp_joins(code):
            n = code.count("\n", 0, off) + 1
            findings.append((rel, n, raw[n - 1].strip(),
                             "a fixed path under the system temporary directory (bound to a name first): two processes "
                             "share it; use tempfile::tempdir() for a directory of the test's own"))
        for m in TMP_LITERAL.finditer(code):
            n = code.count("\n", 0, m.start()) + 1
            findings.append((rel, n, raw[n - 1].strip(),
                             "a fixed /tmp path: two processes share it; use tempfile::tempdir()"))

    allow = load_allowlist(root)
    used = set()
    bad = []
    for rel, n, text, why in sorted(set(findings)):
        hit = next((i for i, (p, t, _) in enumerate(allow) if p == rel and t in text), None)
        if hit is None:
            bad.append((rel, n, text, why))
        else:
            used.add(hit)
    for i, (p, t, _) in enumerate(allow):
        if i not in used:
            print(f"note: scripts/flake-lint-allowlist.txt: `{p}|{t}` matches nothing now; remove it")
    for rel, n, text, why in bad:
        print(f"::error file={rel},line={n}::flake lint: {why}\n    {rel}:{n}: {text}")
    if bad:
        print(f"flake lint: {len(bad)} finding(s). The rules: docs/testing-ci.md, \"Tests that never flake\".")
        return 1
    print(f"flake lint: {len(sources)} files, no skip without a requirement switch, no fixed temporary path "
          f"({len(used)} allowlisted line(s)).")
    return 0


if __name__ == "__main__":
    sys.exit(main())
