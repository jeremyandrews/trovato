#!/usr/bin/env python3
"""The flake gate: the tests a change adds or changes prove stable before merge.

    ./scripts/flake-gate.sh [--base REF] [--select-only] [--prebuilt MANIFEST]
    FLAKE_GATE_SEED=<base seed> ./scripts/flake-gate.sh   # repeat a run's orders

Selection (by diff against the merge base of HEAD and REF, default
origin/main, working tree included):

  * A test function (`#[test]`, `#[tokio::test]` and every attribute whose
    path ends in `test`) with a changed line between its first attribute and
    its closing brace is selected.
  * A changed line in an integration test file outside every test function (a
    helper, a static, a `use`, a macro) selects every test of that file.
  * A changed line in a unit test module (`#[cfg(test)] mod`, a file its
    parent declares under `#[cfg(test)]` or by `#[path]` as a test module, or
    a file named `tests.rs` or `*_test(s).rs` under `src/`) outside every
    test function selects every test of that module; a changed item of a
    test only helper module also selects the unit tests of the package that
    use it.
  * A file in a subdirectory of a `tests/` directory that targets include as
    a module (`mod agent_guide;`) counts as part of those targets.
  * A changed item in a shared test helper (crates/kernel-test-common/src,
    crates/test-utils/src, `tests/common/`, a `tests/` module no target
    includes) selects every test of each integration test file that names
    the item or a helper item that, directly or not, uses it. A changed
    `use` there counts as the names it brings in.
  * A changed fixture that is not Rust (a data file under a `tests/`
    directory, anything in a test plugin, plugins/test_*) selects every test
    of each file that names the file, a directory it is in, or the plugin.
  * Lines that are only whitespace or comments select nothing; a line of a
    string literal is code. Production code outside test modules selects
    nothing: the gate is about tests. Doc tests, the Playwright specs under
    tests/ and the scripts' own tests are not run by the gate.

Run: each selected test runs RUNS (20) times. One run is two processes at
once (lanes A and B) of the binary that holds the test, both on the same
database, Redis and system temporary directory, as two local shard lanes or
two concurrent CI jobs on one machine would be. Each process runs the selected
tests of its target together with the target's other tests (when the target's
weight in .config/ci-test-weights.txt is at most NEIGHBOUR_MAX_WEIGHT
seconds), at the machine's parallelism (--test-threads), in a shuffled order
(libtest's --shuffle-seed, a seed per lane and run, all derived from one
printed base seed). Any failure in any process fails the gate, and the gate
stops after the run it happened in, printing the test, the run, the lane, the
seed, the command that reproduces it and the output.

More than SAMPLE_CAP selected tests: a seeded sample of SAMPLE_CAP runs RUNS
times and the rest REDUCED_RUNS (5) times; both lists are printed. No test
the selection names runs fewer than REDUCED_RUNS times, and a selected test
that the binary does not list fails the gate rather than running zero times.
There is no switch that skips a test or lowers the counts.

Binaries: with --prebuilt (CI), the manifest `scripts/ci-test-shard.sh`
PREBUILD wrote; the kernel's targets run from the bundle (one process per
target, `--exact` names), the rest from their own binaries. Unit tests, and
every test without --prebuilt, are built here with `cargo test --no-run`.

Needs git and python3 for the selection; cargo, PostgreSQL and Redis
(DATABASE_URL, REDIS_URL) for a run that selected integration tests.
docs/testing-ci.md, "The flake gate", says how to read a failure.
"""

from __future__ import annotations

import argparse
import dataclasses
import functools
import json
import os
import random
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
import tomllib
from pathlib import Path

RUNS = 20
REDUCED_RUNS = 5
SAMPLE_CAP = 40
# Seconds, the sum of a target's two CI passes (.config/ci-test-weights.txt):
# a target at most this heavy runs whole beside its selected tests in every
# run; a heavier one runs only its selected tests, so twenty runs of it stay
# inside the gate's budget. About ten seconds a pass.
NEIGHBOUR_MAX_WEIGHT = 20.0

SHARED_HELPER_DIRS = ("crates/kernel-test-common/src/", "crates/test-utils/src/")

TEST_ATTR = re.compile(r"#\s*\[\s*(?:[A-Za-z_][A-Za-z0-9_]*\s*::\s*)*test\b")
IGNORE_ATTR = re.compile(r"#\s*\[\s*ignore\b")
CFG_TEST_ATTR = re.compile(r"#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]")
ITEM_RE = re.compile(
    r"\b(fn|struct|enum|union|trait|impl|mod|const|static|type)\b|\bmacro_rules\s*!"
)
IDENT = r"[A-Za-z_][A-Za-z0-9_]*"
ITEM_NAME_RE = re.compile(r"\s*(?:mut\s+)?(" + IDENT + r")")


# ---------------------------------------------------------------------------
# Rust source, lexed just enough: comments removed, literals blanked
# ---------------------------------------------------------------------------


def code_only(src: str, keep_strings: bool = False) -> str:
    """`src` with comments and the contents of string and char literals
    replaced by spaces, newlines kept, so offsets and line numbers still hold
    and every brace left is a real one. With `keep_strings`, only the
    comments go."""
    out = list(src)
    n = len(src)
    i = 0

    def blank(a: int, b: int) -> None:
        for k in range(a, min(b, n)):
            if out[k] != "\n":
                out[k] = " "

    while i < n:
        c = src[i]
        if c == "/" and i + 1 < n and src[i + 1] == "/":
            j = src.find("\n", i)
            j = n if j < 0 else j
            blank(i, j)
            i = j
            continue
        if c == "/" and i + 1 < n and src[i + 1] == "*":
            depth, j = 1, i + 2
            while j < n and depth:
                if src.startswith("/*", j):
                    depth, j = depth + 1, j + 2
                elif src.startswith("*/", j):
                    depth, j = depth - 1, j + 2
                else:
                    j += 1
            blank(i, j)
            i = j
            continue
        # Raw strings: r"..", r#".."#, br#".."#, cr".."
        m = re.compile(r"(?:b|c)?r(#*)\"").match(src, i)
        if m and (i == 0 or not (src[i - 1].isalnum() or src[i - 1] == "_")):
            close = '"' + m.group(1)
            j = src.find(close, m.end())
            j = n if j < 0 else j + len(close)
            if not keep_strings:
                blank(m.end(), j - len(close))
            i = j
            continue
        if c == '"' or (c in "bc" and i + 1 < n and src[i + 1] == '"' and
                        (i == 0 or not (src[i - 1].isalnum() or src[i - 1] == "_"))):
            start = i + (1 if c == '"' else 2)
            j = start
            while j < n and src[j] != '"':
                j += 2 if src[j] == "\\" else 1
            if not keep_strings:
                blank(start, j)
            i = j + 1
            continue
        if c == "'":
            # A char literal ('x', '\n', '\u{1F600}', '\'') or a lifetime ('a).
            m = re.compile(r"'(?:\\(?:u\{[0-9A-Fa-f]{1,6}\}|x[0-9A-Fa-f]{2}|.)|[^\\'\n])'").match(src, i)
            if m:
                if not keep_strings:
                    blank(i + 1, m.end() - 1)
                i = m.end()
                continue
        i += 1
    return "".join(out)


@dataclasses.dataclass
class Item:
    kind: str  # fn, struct, impl, mod, ...
    name: str
    start_line: int  # first attribute or doc line, 1-based
    end_line: int  # closing brace or semicolon
    is_test: bool = False
    ignored: bool = False
    cfg_test: bool = False


def _line_of(offsets: list[int], pos: int) -> int:
    lo, hi = 0, len(offsets) - 1
    while lo < hi:
        mid = (lo + hi + 1) // 2
        if offsets[mid] <= pos:
            lo = mid
        else:
            hi = mid - 1
    return lo + 1


def parse_items(src: str) -> list[Item]:
    """Every item in the file with its span, nested ones included."""
    code = code_only(src)
    offsets = [0]
    for k, ch in enumerate(code):
        if ch == "\n":
            offsets.append(k + 1)
    items: list[Item] = []
    for m in ITEM_RE.finditer(code):
        kw = m.group(1) or "macro_rules"
        if kw == "impl":
            # `impl<T> Trait<T> for Type<T> where ... {`: the last path before
            # `{` names it, after `for` when there is one.
            head_end = code.find("{", m.end())
            semi = code.find(";", m.end())
            if head_end < 0 or (0 <= semi < head_end):
                continue
            head = re.sub(r"<[^<>{}]*>", " ", code[m.end():head_end])
            head = re.sub(r"<[^<>{}]*>", " ", head)
            head = head.split(" where ")[0]
            part = head.split(" for ")[-1]
            names = re.findall(IDENT, part)
            name = names[-1] if names else "impl"
        else:
            nm = ITEM_NAME_RE.match(code, m.end())
            if not nm:
                continue  # `fn(` types, `impl Trait` in a position, `type` in a generic, ...
            name = nm.group(1)
            if kw in ("const", "static") and name in ("fn", "unsafe", "async", "extern"):
                continue  # `const fn`, `const unsafe fn`: the `fn` match makes the item
        # The body: the first `{` or `;` at paren and bracket depth 0.
        j, depth = m.end(), 0
        body = -1
        while j < len(code):
            ch = code[j]
            if ch in "([":
                depth += 1
            elif ch in ")]":
                depth -= 1
            elif depth <= 0 and ch == ";" and kw not in ("macro_rules",):
                body = j
                break
            elif depth <= 0 and ch == "{":
                body = j
                break
            elif depth <= 0 and ch == "=" and kw in ("const", "static", "type"):
                body = code.find(";", j)  # a const's value may hold braces; ends at `;`
                # ...unless the braces hold the `;`: walk them.
                k, d = j, 0
                while k < len(code):
                    if code[k] in "{([":
                        d += 1
                    elif code[k] in "})]":
                        d -= 1
                    elif code[k] == ";" and d <= 0:
                        break
                    k += 1
                body = k
                break
            j += 1
        if body < 0 or body >= len(code):
            continue
        if code[body] == "{":
            d, k = 0, body
            while k < len(code):
                if code[k] == "{":
                    d += 1
                elif code[k] == "}":
                    d -= 1
                    if d == 0:
                        break
                k += 1
            end = k
        else:
            end = body
        # The prelude: attributes and modifiers since the previous `}`, `;`
        # or `{` (the end of the item before, or the block this one opens in).
        p = m.start() - 1
        while p >= 0 and code[p] not in "};{":
            p -= 1
        # An attribute's own brackets hold no braces or semicolons, but a
        # doc comment is blanked, so the prelude starts at the first token.
        q = p + 1
        while q < m.start() and code[q].isspace():
            q += 1
        prelude = code[q:m.start()]
        # Doc and line comments are blanked in `code`; reach back over the
        # comment lines just above in `src` so a doc change counts as the item.
        start_line = _line_of(offsets, q)
        items.append(
            Item(
                kind=kw,
                name=name,
                start_line=start_line,
                end_line=_line_of(offsets, end),
                is_test=kw == "fn" and bool(TEST_ATTR.search(prelude)),
                ignored=bool(IGNORE_ATTR.search(prelude)),
                cfg_test=bool(CFG_TEST_ATTR.search(prelude)),
            )
        )
    return items


# ---------------------------------------------------------------------------
# The change set
# ---------------------------------------------------------------------------


def git(root: Path, *args: str) -> str:
    return subprocess.run(
        ["git", *args], cwd=root, check=True, capture_output=True, text=True
    ).stdout


def changed_lines(root: Path, base: str) -> tuple[dict[str, set[int] | None], dict[str, set[int]]]:
    """`path -> changed line numbers in the working tree`, `None` meaning the
    whole file (new or untracked), and `path -> anchors`: the lines where
    something was removed, which count as a change even when what is there
    now is blank or a comment (a statement commented out, or deleted between
    two blank lines). Deleted files are left out."""
    out: dict[str, set[int] | None] = {}
    anchors: dict[str, set[int]] = {}
    diff = git(root, "diff", "-U0", "--no-renames", "--no-color", "--no-ext-diff", base, "--", "*.rs")
    path = None
    for line in diff.splitlines():
        if line.startswith("+++ "):
            p = line[4:]
            path = None if p == "/dev/null" else p[2:] if p.startswith("b/") else p
            if path is not None:
                out.setdefault(path, set())
        elif line.startswith("@@") and path is not None:
            m = re.match(r"@@ -\d+(?:,(\d+))? \+(\d+)(?:,(\d+))? @@", line)
            if not m:
                continue
            start, count = int(m.group(2)), int(m.group(3) or "1")
            lines = out[path]
            assert lines is not None
            if count == 0:
                # A pure deletion after line `start`: the lines either side.
                span = {start, start + 1}
            else:
                span = set(range(start, start + count))
            lines.update(span)
        elif line.startswith("-") and not line.startswith("---") and path is not None:
            # A removed line of code (not a comment or a blank): the hunk's
            # lines count whatever they hold now.
            if code_only(line[1:]).strip():
                anchors.setdefault(path, set()).update(span)
        elif line.startswith("new file mode") and path is None:
            pass
    for f in git(root, "ls-files", "--others", "--exclude-standard", "--", "*.rs").splitlines():
        out[f] = None
    # A file new since the base: every line.
    for f in git(root, "diff", "--name-only", "--diff-filter=A", "--no-renames", base, "--", "*.rs").splitlines():
        out[f] = None
    keep = {p: v for p, v in out.items() if (root / p).is_file()}
    return keep, {p: a for p, a in anchors.items() if p in keep and keep[p] is not None}


# ---------------------------------------------------------------------------
# The workspace
# ---------------------------------------------------------------------------


@dataclasses.dataclass
class Package:
    name: str
    dir: str  # relative to the root, "." for the root
    workspace: str = ""  # "" for the root workspace, else the excluded one's directory


def workspace_packages(root: Path) -> list[Package]:
    with open(root / "Cargo.toml", "rb") as f:
        ws = tomllib.load(f)
    pkgs = []
    for member in ws.get("workspace", {}).get("members", []):
        manifest = root / member / "Cargo.toml"
        if not manifest.is_file():
            continue
        with open(manifest, "rb") as f:
            name = tomllib.load(f).get("package", {}).get("name")
        if name:
            pkgs.append(Package(name, member.rstrip("/")))
    # A directory the root workspace excludes that is a workspace of its own
    # (crates/pagefind-harness): its tests are gated too, built from its own
    # manifest.
    for ex in ws.get("workspace", {}).get("exclude", []):
        manifest = root / ex / "Cargo.toml"
        if not manifest.is_file():
            continue
        with open(manifest, "rb") as f:
            name = tomllib.load(f).get("package", {}).get("name")
        if name:
            pkgs.append(Package(name, ex.rstrip("/"), ex.rstrip("/")))
    return pkgs


def changed_files(root: Path, base: str) -> list[str]:
    """Every file changed since `base`, any kind, untracked and deleted
    included: a fixture removed from a directory a test loads changes that
    test."""
    files = set(git(root, "diff", "--name-only", "--no-renames", base).splitlines())
    files |= set(git(root, "ls-files", "--others", "--exclude-standard").splitlines())
    return sorted(files)


def owning_package(pkgs: list[Package], path: str) -> Package | None:
    best = None
    for p in pkgs:
        prefix = "" if p.dir == "." else p.dir + "/"
        if path.startswith(prefix) and (best is None or len(prefix) > len(best.dir) + 1):
            best = p
    return best


def integration_target(pkg: Package, path: str) -> str | None:
    """The integration test target `path` is the root of, by cargo's
    discovery rules (no package declares a [[test]] path): `tests/<t>.rs` or
    `tests/<t>/main.rs`."""
    rel = path[len(pkg.dir) + 1:] if pkg.dir != "." else path
    m = re.fullmatch(r"tests/(" + IDENT + r")\.rs", rel)
    if m:
        return m.group(1)
    m = re.fullmatch(r"tests/(" + IDENT + r")/main\.rs", rel)
    return m.group(1) if m else None


def all_integration_targets(root: Path, pkgs: list[Package]) -> list[tuple[Package, str, str]]:
    out = []
    for p in pkgs:
        tdir = root / p.dir / "tests"
        if not tdir.is_dir():
            continue
        for f in sorted(tdir.iterdir()):
            rel = f.relative_to(root).as_posix()
            if f.suffix == ".rs" and f.is_file():
                t = integration_target(p, rel)
            elif f.is_dir() and (f / "main.rs").is_file():
                rel = (f / "main.rs").relative_to(root).as_posix()
                t = integration_target(p, rel)
            else:
                continue
            if t:
                out.append((p, t, rel))
    return out


def unit_module_path(pkg: Package, path: str) -> str:
    rel = path[len(pkg.dir) + 1:] if pkg.dir != "." else path
    sub = rel[len("src/"):] if rel.startswith("src/") else rel
    sub = sub[:-3] if sub.endswith(".rs") else sub
    parts = sub.split("/")
    if parts[-1] == "mod":
        parts = parts[:-1]
    if parts and parts[0] in ("lib", "main") and len(parts) == 1:
        parts = []
    if parts and parts[0] == "bin":
        parts = parts[2:] if len(parts) > 2 else []
    return "::".join(parts)


# ---------------------------------------------------------------------------
# Selection
# ---------------------------------------------------------------------------


@dataclasses.dataclass
class Pick:
    """One selected unit: a test function, or a whole target or module."""

    kind: str  # "it" (integration target) or "unit" (lib and bin unit tests)
    package: str
    target: str  # integration target name; for "unit", the file's module path
    test: str  # a function name, or "*" for every test of the target or module
    reason: str
    ignored: bool = False
    path: str = ""
    names: tuple[str, ...] = ()  # unit "*": the parsed test function names
    prefix: str = ""  # unit "*": the module path every test of the group starts with

    def key(self) -> tuple[str, str, str, str]:
        return (self.kind, self.package, self.target, self.test)

    def ident(self) -> tuple[str, str, str, str, str]:
        """`key()` and the group: two test modules of one file are two picks."""
        return (*self.key(), self.prefix)


def _changed_code(src_lines: list[str], lines: set[int] | None, anchors: set[int] = frozenset()) -> set[int]:
    """The changed lines that hold code, not only whitespace or comments, and
    the lines where code was removed, whatever they hold now."""
    if lines is None:
        lines = set(range(1, len(src_lines) + 1))
    return {n for n in lines if 1 <= n <= len(src_lines) and (src_lines[n - 1].strip() or n in anchors)}


GENERIC_DIRS = {"fixtures", "fixture", "data", "golden", "common", "tests", "src"}
CONTAINERS = {"impl", "mod", "trait"}


def _innermost(items: list[Item], n: int) -> Item | None:
    inner = [it for it in items if it.start_line <= n <= it.end_line]
    return min(inner, key=lambda it: it.end_line - it.start_line) if inner else None


def _seed_names(items: list[Item], lines: list[str], changed: set[int]) -> set[str]:
    """The names a change to a helper file touches: the innermost item of each
    changed line; for a changed `use`, the names it brings in; for any other
    line outside every item, every item of the file."""
    names: set[str] = set()
    for n in changed:
        it = _innermost(items, n)
        if it is not None:
            names.add(it.name)
            continue
        line = lines[n - 1]
        m = re.match(r"\s*(?:pub(?:\([^)]*\))?\s+)?use\b(.*)", line)
        if m:
            body = re.sub(r"\bas\s+(" + IDENT + ")", r" \1", m.group(1))
            names.update(w for w in re.findall(IDENT, body.split("::")[-1]) if w not in ("self", "super", "crate"))
            continue
        if re.match(r"\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+" + IDENT + r"\s*;|\s*#!?\[", line):
            continue
        names.update(it.name for it in items if it.kind not in CONTAINERS)
    return names


def _closure(seeds: set[str], files: dict[str, tuple[list[str], list[Item]]]) -> set[str]:
    """`seeds` and every item in `files` that names one, until nothing new:
    a test that calls `defer_cleanup` runs through `run_deferred_cleanups`."""
    names = set(seeds)
    bodies = []
    for lines, items in files.values():
        for it in items:
            if it.kind not in CONTAINERS:
                bodies.append((it.name, "\n".join(lines[it.start_line - 1:it.end_line])))
    while True:
        pat = re.compile(r"\b(?:" + "|".join(re.escape(n) for n in sorted(names)) + r")\b")
        new = {name for name, body in bodies if name not in names and pat.search(body)}
        if not new:
            return names
        names |= new


@functools.lru_cache(maxsize=None)
def _lexed_file(path: str, stamp: tuple[int, int]) -> str:
    """A file's code with its strings kept, read and lexed once per version
    (`stamp`: modification time and size), however many files ask."""
    return code_only(Path(path).read_text(encoding="utf-8", errors="replace"), keep_strings=True)


def _lexed(p: Path) -> str:
    st = p.stat()
    return _lexed_file(str(p), (st.st_mtime_ns, st.st_size))


def _declared_test_module(root: Path, path: str) -> tuple[bool, str | None]:
    """Whether a `src/` file is a module its parent declares under
    `#[cfg(test)]`, and, for a file a `#[path]` attribute names, the module
    path it really has (`stage/plan_tests.rs` is `stage::plan::tests`)."""
    p = root / path
    stem = p.stem
    cfg = r"#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]"
    attr = r"(?:#\s*\[[^\]]*\]\s*)*"
    for cand in sorted(p.parent.glob("*.rs")):
        if cand == p:
            continue
        text = _lexed(cand)
        if p.name not in text:
            continue
        m = re.search(r"((?:" + attr + r"))#\s*\[\s*path\s*=\s*\"" + re.escape(p.name) + r"\"\s*\]\s*(" + attr + r")(?:pub(?:\([^)]*\))?\s+)?mod\s+(" + IDENT + r")\s*;", text)
        if m:
            declared_in = cand.relative_to(root).as_posix()
            return bool(re.search(cfg, m.group(1) + m.group(2))), (declared_in, m.group(3))
    # The ordinary parent: lib.rs or main.rs beside it, `<dir>.rs` or `<dir>/mod.rs` above it.
    parents = [p.parent / "lib.rs", p.parent / "main.rs", p.parent / "mod.rs", p.parent.with_suffix(".rs")]
    for par in parents:
        if par == p or not par.is_file():
            continue
        text = _lexed(par)
        m = re.search(r"(" + attr + r")(?:pub(?:\([^)]*\))?\s+)?mod\s+" + re.escape(stem) + r"\s*;", text)
        if m:
            return bool(re.search(cfg, m.group(1))), None
    return False, None


def _unit_groups(pkg: Package, path: str, src: str, root: Path) -> list[tuple[str, tuple[str, ...]]]:
    """The unit test groups of a `src/` file: `(module path prefix, the test
    functions in it)` for each `#[cfg(test)]` module, or the whole file when it
    is test code itself."""
    items = parse_items(src)
    tests = [t for t in items if t.is_test and not t.ignored]
    modpath = _unit_modpath(root, pkg, path)
    cfg_file, _ = _declared_test_module(root, path)
    if cfg_file or re.search(r"(^|/)(tests|[a-z0-9_]+_tests?)(\.rs$|/)", path):
        return [(modpath, tuple(t.name for t in tests))]
    out = []
    for mod in (it for it in items if it.kind == "mod" and it.cfg_test):
        inside = tuple(t.name for t in tests if mod.start_line <= t.start_line <= mod.end_line)
        out.append((f"{modpath}::{mod.name}" if modpath else mod.name, inside))
    return out


def _unit_modpath(root: Path, pkg: Package, path: str) -> str:
    _, declared = _declared_test_module(root, path)
    if declared:
        declared_in, mod = declared
        parent = unit_module_path(pkg, declared_in)
        return f"{parent}::{mod}" if parent else mod
    return unit_module_path(pkg, path)


def select(root: Path, base: str) -> tuple[list[Pick], list[str]]:
    """The tests the change set selects, and notes for the printout."""
    pkgs = workspace_packages(root)
    by_name = {p.name: p for p in pkgs}
    changes, anchors = changed_lines(root, base)
    targets = all_integration_targets(root, pkgs)
    target_code: dict[str, str] = {}

    def tcode(tpath: str) -> str:
        if tpath not in target_code:
            target_code[tpath] = code_only((root / tpath).read_text(encoding="utf-8", errors="replace"), keep_strings=True)
        return target_code[tpath]

    picks: dict[tuple[str, str, str, str, str], Pick] = {}
    notes: list[str] = []
    shared_seeds: dict[str, set[str]] = {}  # shared helper file -> names changed in it
    unit_seeds: dict[str, set[str]] = {}  # package -> names changed in its #[cfg(test)] helper files

    def add(p: Pick) -> None:
        picks.setdefault(p.ident(), p)

    def including_targets(pkg: Package, rel: str) -> list[tuple[Package, str, str]]:
        """The integration targets of `pkg` that include `tests/<sub>/...` as a module."""
        sub = rel.split("/")[1]
        sub = sub[:-3] if sub.endswith(".rs") else sub
        pat = re.compile(r"\bmod\s+" + re.escape(sub) + r"\s*[;{]|#\s*\[\s*path\s*=\s*\"[^\"]*\b" + re.escape(sub) + r"\b")
        return [(p, t, tp) for p, t, tp in targets if p.name == pkg.name and pat.search(tcode(tp))]

    for path in sorted(changes):
        pkg = owning_package(pkgs, path)
        if pkg is None:
            continue
        src = (root / path).read_text(encoding="utf-8", errors="replace")
        # Comments go, string contents stay: a changed line of a multi-line
        # literal (inline JSON, SQL) is a change.
        cl = code_only(src, keep_strings=True).split("\n")
        changed = _changed_code(cl, changes[path], anchors.get(path, set()))
        if not changed:
            continue
        items = parse_items(src)
        tests = [it for it in items if it.is_test]
        rel = path[len(pkg.dir) + 1:] if pkg.dir != "." else path

        def test_hits() -> tuple[list[tuple[Item, set[int]]], set[int]]:
            hits, loose = [], set(changed)
            for t in tests:
                h = {n for n in changed if t.start_line <= n <= t.end_line}
                if h:
                    hits.append((t, h))
                    loose -= h
            return hits, loose

        target = integration_target(pkg, path)
        if target is not None:
            hits, loose = test_hits()
            for t, h in hits:
                add(Pick("it", pkg.name, target, t.name, f"test changed ({path}:{min(h)})", t.ignored, path))
            if loose:
                add(Pick("it", pkg.name, target, "*", f"helper or fixture changed ({path}:{min(loose)})", False, path))
            continue

        shared = any(path.startswith(d) for d in SHARED_HELPER_DIRS) or rel.startswith("tests/common")
        if rel.startswith("tests/") and not shared:
            # A module of one or more targets (`mod agent_guide;`): part of
            # their source, so the same rules as the target's own file.
            inc = including_targets(pkg, rel)
            if inc:
                hits, loose = test_hits()
                for p, t, _ in inc:
                    for it, h in hits:
                        add(Pick("it", p.name, t, it.name, f"test changed ({path}:{min(h)})", it.ignored, path))
                    if loose:
                        add(Pick("it", p.name, t, "*", f"helper or fixture changed ({path}:{min(loose)})", False, path))
                continue
            shared = True
        if shared:
            shared_seeds.setdefault(path, set()).update(_seed_names(items, cl, changed))
            # A shared helper crate's own unit tests are unit tests like any.
            if not (rel.startswith("src/") or "/src/" in rel):
                continue

        if rel.startswith("src/") or "/src/" in rel:
            modpath = _unit_modpath(root, pkg, path)
            hits, loose = test_hits()
            for t, h in hits:
                add(Pick("unit", pkg.name, modpath, t.name, f"test changed ({path}:{min(h)})", t.ignored, path))
            if not loose:
                continue
            groups = _unit_groups(pkg, path, src, root)
            cfg_file, _ = _declared_test_module(root, path)
            whole = cfg_file or re.search(r"(^|/)(tests|[a-z0-9_]+_tests?)(\.rs$|/)", path)
            for prefix, inside in groups:
                if whole:
                    add(Pick("unit", pkg.name, modpath, "*", f"test helper changed ({path}:{min(loose)})", False, path, inside, prefix))
                    continue
                mod = next((m for m in items if m.kind == "mod" and m.cfg_test
                            and (f"{modpath}::{m.name}" if modpath else m.name) == prefix), None)
                h = {n for n in loose if mod and mod.start_line <= n <= mod.end_line}
                if h:
                    add(Pick("unit", pkg.name, modpath, "*", f"test module helper changed ({path}:{min(h)})", False, path, inside, prefix))
            if not whole:
                # A `#[cfg(test)]` item outside every test module (a helper
                # the file's tests share): the tests of the file that use it.
                mods = [m for m in items if m.kind == "mod" and m.cfg_test]
                local: set[str] = set()
                for n in loose:
                    if any(m.start_line <= n <= m.end_line for m in mods):
                        continue
                    around = [it for it in items if it.start_line <= n <= it.end_line]
                    if any(it.cfg_test for it in around):
                        inner = [it for it in around if it.kind not in CONTAINERS] or around
                        local.add(min(inner, key=lambda it: it.end_line - it.start_line).name)
                if local:
                    names = _closure(local, {path: (cl, items)})
                    pat = re.compile(r"\b(?:" + "|".join(re.escape(x) for x in sorted(names)) + r")\b")
                    why = f"test helper changed ({path}:{min(loose)}: {', '.join(sorted(local))})"
                    for prefix, inside in groups:
                        mod = next((m for m in mods if (f"{modpath}::{m.name}" if modpath else m.name) == prefix), None)
                        if mod and pat.search("\n".join(cl[mod.start_line - 1:mod.end_line])):
                            add(Pick("unit", pkg.name, modpath, "*", why, False, path, inside, prefix))
                    for t in tests:
                        if any(m.start_line <= t.start_line <= m.end_line for m in mods):
                            continue
                        if pat.search("\n".join(cl[t.start_line - 1:t.end_line])):
                            add(Pick("unit", pkg.name, modpath, t.name, why, t.ignored, path))
            if cfg_file:
                # A test only helper module (`#[cfg(test)] mod test_log;`):
                # the unit tests that use what changed, anywhere in the package.
                unit_seeds.setdefault(pkg.name, set()).update(_seed_names(items, cl, loose))

    # Fixtures that are not Rust test code: a data file under a `tests/`
    # directory, and anything in a test plugin (plugins/test_*). The targets
    # that name the file, a directory it is in, or the plugin are selected;
    # a shared helper that names one counts as changed.
    fixture_tokens: dict[str, str] = {}
    for f in changed_files(root, base):
        m = re.match(r"plugins/(test_[A-Za-z0-9_]+)/", f)
        if m:
            fixture_tokens.setdefault(m.group(1), f)
            continue
        if f.endswith(".rs"):
            continue
        pkg = owning_package(pkgs, f)
        if pkg is None:
            if f.startswith("tests/") or re.search(r"(_test\.py|-test\.sh)$", f):
                notes.append(f"{f}: not a Rust test; the gate does not run it")
            continue
        rel = f[len(pkg.dir) + 1:] if pkg.dir != "." else f
        if rel.startswith("tests/"):
            fixture_tokens.setdefault(Path(f).name, f)
            for comp in rel.split("/")[1:-1]:
                if comp not in GENERIC_DIRS:
                    fixture_tokens.setdefault(comp, f)
    helper_universe: dict[str, tuple[list[str], list[Item]]] = {}
    for d in (SHARED_HELPER_DIRS if (fixture_tokens or shared_seeds) else ()):
        for p in (root / d).rglob("*.rs"):
            helper_universe[p.relative_to(root).as_posix()] = None  # type: ignore[assignment]
    for pk in (pkgs if (fixture_tokens or shared_seeds) else ()):
        tdir = root / pk.dir / "tests"
        if tdir.is_dir():
            for p in tdir.rglob("*.rs"):
                r = p.relative_to(root).as_posix()
                if integration_target(pk, r) is None:
                    helper_universe[r] = None  # type: ignore[assignment]
    for h in list(helper_universe):
        s = (root / h).read_text(encoding="utf-8", errors="replace")
        helper_universe[h] = (code_only(s, keep_strings=True).split("\n"), parse_items(s))
    for token, f in sorted(fixture_tokens.items()):
        pat = re.compile(r"(?<![A-Za-z0-9_])" + re.escape(token) + r"(?![A-Za-z0-9_])")
        hits = 0
        for pkg, t, tpath in targets:
            if pat.search(tcode(tpath)):
                hits += 1
                add(Pick("it", pkg.name, t, "*", f"names fixture {f} ({token})", False, tpath))
        for h, (lines, items) in helper_universe.items():
            for n, line in enumerate(lines, 1):
                if pat.search(line):
                    it = _innermost(items, n)
                    if it is not None:
                        shared_seeds.setdefault(h, set()).add(it.name)
                        hits += 1
        if not hits:
            notes.append(f"fixture {f} ({token}) is named by no test file or shared helper; nothing selected for it")

    if shared_seeds:
        seeds = set().union(*shared_seeds.values())
        names = _closure(seeds, helper_universe)
        pat = re.compile(r"\b(" + "|".join(re.escape(n) for n in sorted(names)) + r")\b")
        hits = 0
        for pkg, t, tpath in targets:
            m = pat.search(code_only((root / tpath).read_text(encoding="utf-8", errors="replace")))
            if m:
                hits += 1
                add(Pick("it", pkg.name, t, "*", f"uses {m.group(1)}, a shared helper the change reaches", False, tpath))
        notes.append(f"shared helpers {', '.join(sorted(shared_seeds))}: changed {', '.join(sorted(seeds))}"
                     f" (with what calls them, {len(names)} name(s)); {hits} target(s) use one")
        if not hits:
            notes.append("no test file uses a changed shared helper; nothing selected for it")

    for pkg_name, seeds in sorted(unit_seeds.items()):
        pkg = by_name[pkg_name]
        srcs = {p.relative_to(root).as_posix(): p.read_text(encoding="utf-8", errors="replace")
                for p in (root / pkg.dir / "src").rglob("*.rs")} if (root / pkg.dir / "src").is_dir() else {}
        universe = {}
        for r, s in srcs.items():
            cfg_file, _ = _declared_test_module(root, r)
            if cfg_file:
                universe[r] = (code_only(s, keep_strings=True).split("\n"), parse_items(s))
        names = _closure(seeds, universe)
        pat = re.compile(r"\b(" + "|".join(re.escape(n) for n in sorted(names)) + r")\b")
        for r, s in sorted(srcs.items()):
            for prefix, inside in _unit_groups(pkg, r, s, root):
                if pat.search(code_only(s)):
                    add(Pick("unit", pkg.name, _unit_modpath(root, pkg, r), "*",
                             f"uses a changed test helper ({', '.join(sorted(seeds))})", False, r, inside, prefix))
    return sorted(picks.values(), key=lambda p: p.ident()), notes


# ---------------------------------------------------------------------------
# Binaries
# ---------------------------------------------------------------------------


@dataclasses.dataclass
class Binary:
    exe: str
    cwd: str
    prefix: str  # the bundle's `<target>::`, else ""


def load_manifest(path: str) -> tuple[dict[str, Binary], dict[tuple[str, str], Binary]]:
    """`module <target> <exe>` and `test <pkg> <target> <exe> <dir>` lines of
    the prebuilt manifest (scripts/ci-test-shard.sh)."""
    modules: dict[str, Binary] = {}
    tests: dict[tuple[str, str], Binary] = {}
    root = Path(__file__).resolve().parent.parent
    kernel_dir = str(root / "crates" / "kernel")
    for line in Path(path).read_text().splitlines():
        f = line.split()
        if len(f) == 3 and f[0] == "module":
            modules[f[1]] = Binary(f[2], kernel_dir, f[1] + "::")
        elif len(f) == 5 and f[0] == "test":
            tests[(f[1], f[2])] = Binary(f[3], f[4], "")
    return modules, tests


def cargo_build(root: Path, its: set[tuple[str, str]], units: set[str]) -> dict[tuple[str, str, str], list[str]]:
    """Build the test binaries: `(pkg, kind, target) -> executables`, kind
    `test` for an integration target and `unit` for a package's lib and bin
    unit test binaries. One cargo invocation per workspace."""
    ws_of = {p.name: p.workspace for p in workspace_packages(root)}
    out: dict[tuple[str, str, str], list[str]] = {}
    for ws in sorted({ws_of.get(p, "") for p, _ in its} | {ws_of.get(p, "") for p in units}):
        out.update(_cargo_build_one(
            root, ws,
            {(p, t) for p, t in its if ws_of.get(p, "") == ws},
            {p for p in units if ws_of.get(p, "") == ws},
        ))
    return out


def _cargo_build_one(root: Path, ws: str, its: set[tuple[str, str]], units: set[str]) -> dict[tuple[str, str, str], list[str]]:
    if not its and not units:
        return {}
    args = ["cargo", "test", "--no-run", "--message-format=json-render-diagnostics"]
    if ws:
        args += ["--manifest-path", f"{ws}/Cargo.toml"]
    for pkg in sorted({p for p, _ in its} | units):
        args += ["-p", pkg]
    for _, t in sorted(its):
        args += ["--test", t]
    if units:
        args += ["--lib", "--bins"]
    print("building:", shlex.join(args), flush=True)
    proc = subprocess.run(args, cwd=root, stdout=subprocess.PIPE, text=True)
    out: dict[tuple[str, str, str], list[str]] = {}
    for line in proc.stdout.splitlines():
        try:
            msg = json.loads(line)
        except json.JSONDecodeError:
            continue
        if msg.get("reason") != "compiler-artifact" or not msg.get("executable"):
            continue
        if not msg.get("profile", {}).get("test"):
            continue
        pkg_id = msg["package_id"]
        name = msg["manifest_path"]
        kinds = msg["target"]["kind"]
        pkg = None
        m = re.search(r"#([A-Za-z0-9_\-]+)@", pkg_id)
        if m:
            pkg = m.group(1)
        if pkg is None:
            with open(name, "rb") as f:
                pkg = tomllib.load(f)["package"]["name"]
        if "test" in kinds:
            out.setdefault((pkg, "test", msg["target"]["name"]), []).append(msg["executable"])
        else:
            out.setdefault((pkg, "unit", ""), []).append(msg["executable"])
    if proc.returncode != 0:
        raise SystemExit("flake gate: the build failed (above)")
    return out


def list_tests(b: Binary) -> list[tuple[str, bool]]:
    """`(name without the bundle prefix, ignored)` for every test `b` holds
    (its target's share of a bundle)."""
    env = dict(os.environ, RUSTC_BOOTSTRAP="1")
    every = subprocess.run([b.exe, "--list", "--format", "terse"], cwd=b.cwd, env=env,
                           check=True, capture_output=True, text=True).stdout
    ign = subprocess.run([b.exe, "--list", "--format", "terse", "--ignored"], cwd=b.cwd, env=env,
                         check=True, capture_output=True, text=True).stdout
    ignored = {ln[: -len(": test")] for ln in ign.splitlines() if ln.endswith(": test")}
    out = []
    for ln in every.splitlines():
        if not ln.endswith(": test"):
            continue
        name = ln[: -len(": test")]
        if b.prefix:
            if not name.startswith(b.prefix):
                continue
            out.append((name[len(b.prefix):], name in ignored))
        else:
            out.append((name, name in ignored))
    return out


# ---------------------------------------------------------------------------
# The run
# ---------------------------------------------------------------------------


@dataclasses.dataclass
class Unit:
    """What one lane runs as one process: a binary and the test names."""

    label: str  # `<package> <target>` or `<package> unit tests (<exe>)`
    binary: Binary
    selected: list[str]  # full names (without bundle prefix) the change selected
    neighbours: list[str]  # the target's other tests, run beside them
    sampled: set[str] = dataclasses.field(default_factory=set)

    def names_for(self, run: int) -> list[str]:
        if run <= REDUCED_RUNS:
            sel = self.selected
        else:
            sel = [n for n in self.selected if n in self.sampled]
        if not sel:
            return []
        return sorted(set(sel) | set(self.neighbours))


def load_weights(root: Path) -> dict[str, float]:
    w = {}
    f = root / ".config" / "ci-test-weights.txt"
    if f.is_file():
        for line in f.read_text().splitlines():
            # `<package>::<target> <seconds>`, some lines with a further
            # column after the seconds.
            parts = line.split()
            if len(parts) >= 2 and "::" in parts[0] and not line.startswith("#"):
                try:
                    w[parts[0]] = float(parts[1])
                except ValueError:
                    pass
    return w


def match_names(listed: list[tuple[str, bool]], fn: str, modpath: str | None) -> list[tuple[str, bool]]:
    out = []
    for name, ign in listed:
        segs = name.split("::")
        if segs[-1] != fn:
            continue
        if modpath is not None and modpath and not name.startswith(modpath + "::"):
            continue
        out.append((name, ign))
    return out


def plan_units(root: Path, picks: list[Pick], prebuilt: str | None) -> list[Unit]:
    its = {(p.package, p.target) for p in picks if p.kind == "it"}
    unit_pkgs = {p.package for p in picks if p.kind == "unit"}
    modules: dict[str, Binary] = {}
    tests: dict[tuple[str, str], Binary] = {}
    built: dict[tuple[str, str, str], list[str]] = {}
    if prebuilt:
        modules, tests = load_manifest(prebuilt)
        missing = {(p, t) for p, t in its if t not in modules and (p, t) not in tests}
        built = cargo_build(root, missing, unit_pkgs)
    else:
        built = cargo_build(root, its, unit_pkgs)
    pkgs = {p.name: p for p in workspace_packages(root)}
    weights = load_weights(root)
    threads_note = []
    units: list[Unit] = []
    errors: list[str] = []

    # Integration targets: one unit each.
    for pkg, t in sorted(its):
        if t in modules and prebuilt:
            b = modules[t]
        elif (pkg, t) in tests:
            b = tests[(pkg, t)]
        else:
            exes = built.get((pkg, "test", t), [])
            if not exes:
                errors.append(f"no test binary was built for {pkg}'s {t}")
                continue
            b = Binary(exes[-1], str(root / pkgs[pkg].dir), "")
        listed = list_tests(b)
        sel: set[str] = set()
        for p in picks:
            if p.kind != "it" or p.package != pkg or p.target != t:
                continue
            if p.test == "*":
                sel |= {n for n, ign in listed if not ign}
                continue
            found = match_names(listed, p.test, None)
            if not found:
                errors.append(f"{pkg} {t}: the selected test {p.test} is not in the binary's list")
            for n, ign in found:
                if ign:
                    threads_note.append(f"{pkg} {t}::{n} is #[ignore]: CI does not run it, nor does the gate")
                else:
                    sel.add(n)
        weight = weights.get(f"{pkg}::{t}")
        rest = [n for n, ign in listed if not ign and n not in sel]
        if weight is not None and weight > NEIGHBOUR_MAX_WEIGHT and rest:
            threads_note.append(f"{pkg} {t}: weight {weight:g} s > {NEIGHBOUR_MAX_WEIGHT:g} s, so its {len(rest)} other test(s) do not run beside the selection")
            rest = []
        if sel:
            units.append(Unit(f"{pkg} {t}", b, sorted(sel), rest))

    # Unit tests: one unit per package binary that holds a selected test.
    for pkg in sorted(unit_pkgs):
        exes = built.get((pkg, "unit", ""), [])
        bins = [Binary(e, str(root / pkgs[pkg].dir), "") for e in exes]
        lists = [(b, list_tests(b)) for b in bins]
        per_bin: dict[str, set[str]] = {}
        neighbours: dict[str, set[str]] = {}
        for p in picks:
            if p.kind != "unit" or p.package != pkg:
                continue
            fns = [p.test] if p.test != "*" else list(p.names)
            found_any = False
            for b, listed in lists:
                for fn in fns:
                    # By module path first; a module whose path the file
                    # name does not give (a `#[path]` or an inline `mod`)
                    # by name alone, which can only select more.
                    hits = match_names(listed, fn, p.target) or match_names(listed, fn, None)
                    for n, ign in hits:
                        found_any = True
                        if ign:
                            threads_note.append(f"{pkg} unit {n} is #[ignore]: CI does not run it, nor does the gate")
                            continue
                        per_bin.setdefault(b.exe, set()).add(n)
                if p.test == "*" and p.prefix:
                    # Every test of the module, also those a macro made.
                    for n, ign in listed:
                        if n.startswith(p.prefix + "::") and not ign:
                            per_bin.setdefault(b.exe, set()).add(n)
                            found_any = True
                # The neighbours of a unit test: the tests of the same file.
                if p.target:
                    for n, ign in listed:
                        if n.startswith(p.target + "::") and not ign:
                            neighbours.setdefault(b.exe, set()).add(n)
            if not found_any and fns:
                errors.append(f"{pkg} unit tests: the selected test(s) {', '.join(fns)} of {p.path} are in no unit test binary's list")
        for b, _ in lists:
            sel = per_bin.get(b.exe)
            if sel:
                units.append(Unit(f"{pkg} unit tests ({Path(b.exe).name})", b, sorted(sel),
                                  sorted(neighbours.get(b.exe, set()) - sel)))
    for n in threads_note:
        print("note:", n)
    if errors:
        for e in errors:
            print("::error::flake gate:", e)
        raise SystemExit(1)
    return units


def run_gate(units: list[Unit], seed: int, threads: int, rerun: str = "./scripts/flake-gate.sh") -> int:
    """Run the units RUNS times in two lanes; 0 when every process passed.
    `rerun` is the command line that repeats the whole gate."""
    total = sum(len(u.selected) for u in units)
    every = [(u.label, n) for u in units for n in u.selected]
    if total > SAMPLE_CAP:
        sample = set(random.Random(seed).sample(every, SAMPLE_CAP))
        for u in units:
            u.sampled = {n for (lab, n) in sample if lab == u.label}
        print(f"{total} selected tests are more than {SAMPLE_CAP}: a sample of {SAMPLE_CAP} runs {RUNS} times, the rest {REDUCED_RUNS} times.")
        print("the sample:")
        for lab, n in sorted(sample):
            print(f"  {lab}: {n}")
        print(f"the rest ({REDUCED_RUNS} runs):")
        for lab, n in sorted(set(every) - sample):
            print(f"  {lab}: {n}")
    else:
        for u in units:
            u.sampled = set(u.selected)
    print(f"flake gate: {total} selected test(s) in {len(units)} binary unit(s), {RUNS} runs of two concurrent lanes, "
          f"--test-threads={threads}, base seed {seed}")
    for u in units:
        print(f"  {u.label}: {len(u.selected)} selected, {len(u.neighbours)} beside them")
    # The processes' output: a directory made for this invocation alone
    # (removed when the gate passes), or FLAKE_GATE_LOGS (CI uploads it).
    if os.environ.get("FLAKE_GATE_LOGS"):
        work = Path(os.environ["FLAKE_GATE_LOGS"])
        work.mkdir(parents=True, exist_ok=True)
        own_dir = False
    else:
        work = Path(tempfile.mkdtemp(prefix="flake-gate-"))
        own_dir = True
    started = time.time()
    for run in range(1, RUNS + 1):
        t0 = time.time()
        # One target at a time, its two copies at once: the copies are what
        # must meet, and a process per target for every target at once would
        # take more database connections than a server has.
        failures = []
        nprocs = 0
        for ui, u in enumerate(units):
            names = u.names_for(run)
            if not names:
                continue
            procs = []
            for lane_i, lane in enumerate("AB"):
                lane_seed = seed + 2 * (run - 1) + lane_i
                cmd = [u.binary.exe, "--exact", *(u.binary.prefix + n for n in names), f"--test-threads={threads}",
                       "-Z", "unstable-options", f"--shuffle-seed={lane_seed}"]
                env = dict(os.environ, RUSTC_BOOTSTRAP="1", CARGO_MANIFEST_DIR=u.binary.cwd)
                if shutil.which("cargo"):
                    env.setdefault("CARGO", shutil.which("cargo") or "")
                log = work / f"run{run}-lane{lane}-unit{ui}.log"
                fh = open(log, "w")
                procs.append((u, lane, lane_seed, names, cmd, log, fh,
                              subprocess.Popen(cmd, cwd=u.binary.cwd, env=env, stdout=fh, stderr=subprocess.STDOUT)))
            nprocs += len(procs)
            for u, lane, lane_seed, names, cmd, log, fh, p in procs:
                rc = p.wait()
                fh.close()
                text = log.read_text(errors="replace")
                failed = [f[len(u.binary.prefix):] if u.binary.prefix and f.startswith(u.binary.prefix) else f
                          for f in re.findall(r"^test (\S+) \.\.\. FAILED", text, re.M)]
                m = re.search(r"^test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored", text, re.M)
                ran = int(m.group(1)) + int(m.group(2)) if m else 0
                if rc != 0 or failed or ran != len(names):
                    failures.append((u, lane, lane_seed, names, cmd, log, failed, rc, ran))
        print(f"  run {run}/{RUNS}: {nprocs} process(es), {'ok' if not failures else 'FAILED'} in {time.time() - t0:.0f} s", flush=True)
        if failures:
            for u, lane, lane_seed, names, cmd, log, failed, rc, ran in failures:
                tests = ", ".join(failed) if failed else f"(the process: exit {rc}, {ran} of {len(names)} tests reported)"
                sel = [f for f in failed if f in u.selected]
                kind = "selected" if sel or not failed else "beside the selection"
                print(f"::error::flake gate: {u.label}: {tests} failed ({kind}) in run {run} of {RUNS}, lane {lane}, seed {lane_seed} (base seed {seed})")
                print("reproduce, as the gate ran it (the other lane ran at the same time):")
                print(f"  (cd {shlex.quote(u.binary.cwd)} && RUSTC_BOOTSTRAP=1 {shlex.join(cmd)})")
                print(f"  or the whole gate: FLAKE_GATE_SEED={seed} {rerun}")
                print(f"---- output of run {run}, lane {lane}: {u.label} ----")
                lines = log.read_text(errors="replace").splitlines()
                print("\n".join(lines[-300:]))
                print("---- end ----")
            print(f"flake gate: FAILED in run {run} of {RUNS}, after {time.time() - started:.0f} s; every process's output is in {work}")
            return 1
    print(f"flake gate: every selected test passed {RUNS} of {RUNS} runs in both lanes"
          f"{'' if total <= SAMPLE_CAP else f' (the rest {REDUCED_RUNS} of {REDUCED_RUNS})'}, {time.time() - started:.0f} s")
    if own_dir:
        shutil.rmtree(work, ignore_errors=True)
    return 0


def print_selection(picks: list[Pick], notes: list[str]) -> None:
    for n in notes:
        print("note:", n)
    if not picks:
        print("flake gate: the change adds or changes no test; nothing to run.")
        return
    print(f"flake gate: the change selects {len(picks)} test(s) or test group(s):")
    for p in picks:
        what = "every test" if p.test == "*" else p.test
        where = p.target if p.kind == "it" else f"unit tests{' ' + p.target if p.target else ''}"
        print(f"  {p.package} {where}: {what}{' (#[ignore])' if p.ignored else ''}  [{p.reason}]")


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description="The flake gate (docs/testing-ci.md, \"The flake gate\").")
    ap.add_argument("--base", default="origin/main", help="the ref the change is measured against (its merge base with HEAD)")
    ap.add_argument("--select-only", action="store_true", help="print the selection and stop")
    ap.add_argument("--prebuilt", help="run from the binaries this PREBUILD manifest names")
    args = ap.parse_args(argv)
    root = Path(git(Path.cwd(), "rev-parse", "--show-toplevel").strip())
    merge_base = git(root, "merge-base", "HEAD", args.base).strip()
    print(f"flake gate: changes since {merge_base[:12]} (merge base of HEAD and {args.base}), working tree included")
    picks, notes = select(root, merge_base)
    print_selection(picks, notes)
    gh_out = os.environ.get("GITHUB_OUTPUT")
    if gh_out:
        with open(gh_out, "a") as f:
            f.write(f"selected={len(picks)}\n")
    if args.select_only or not picks:
        return 0
    runnable = [p for p in picks if not (p.ignored and p.test != "*")]
    if not runnable:
        print("flake gate: every selected test is #[ignore]; nothing to run.")
        return 0
    if any(p.kind == "it" for p in runnable):
        for var in ("DATABASE_URL", "REDIS_URL"):
            if not os.environ.get(var):
                print(f"::error::flake gate: {var} is not set, and the change selects integration tests, which need "
                      "PostgreSQL and Redis (`docker compose up`; AGENTS.md, Commands)")
                return 1
    seed_env = os.environ.get("FLAKE_GATE_SEED", "")
    if seed_env and not seed_env.isdigit():
        print(f"::error::flake gate: FLAKE_GATE_SEED must be the base seed a gate printed, a number, not {seed_env!r}")
        return 2
    seed = int(seed_env) if seed_env else random.SystemRandom().randrange(1, 2**31)
    threads = os.cpu_count() or 4
    units = plan_units(root, runnable, args.prebuilt)
    if not units:
        print("::error::flake gate: the selection names tests, but none was found to run")
        return 1
    rerun = shlex.join(["./scripts/flake-gate.sh", "--base", args.base, *(["--prebuilt", args.prebuilt] if args.prebuilt else [])])
    return run_gate(units, seed, threads, rerun)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
