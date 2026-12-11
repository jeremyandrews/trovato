#!/usr/bin/env python3
"""B5: BASELINE.md tables for one scale point, read from its committed reports.

Usage: tables.py <results dir for one scale point> <scale label>
scripts/bench.sh figures come from its JSON (`median_ms`, `p99_ms`: the median
over the runs of each run's median and p99). Goose figures come from Goose's
own Markdown report of each run (50%ile, 99%ile, RPS), median over the runs.

Every row needs its full set of runs (3); a missing run stops the script
rather than publishing a median of fewer. A target component with no
measurement is named in the result, never counted as met. A Goose rate is a
route's share of its scenario's mix, not the route measured alone, so it is
shown but does not decide the throughput verdict.
"""
import glob
import json
import os
import statistics
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from summarize import goose_md  # noqa: E402


RUNS = 3


class Incomplete(Exception):
    """A report set is missing runs the tables are described as covering."""


def bench(d, name, required=False):
    p = f"{d}/{name}.json"
    if not os.path.exists(p):
        if required:
            raise Incomplete(f"{p} is missing")
        return None
    pages = json.load(open(p))["pages"]
    if required:
        for page, v in pages.items():
            if len(v["runs"]) != RUNS:
                raise Incomplete(f"{p} page {page} has {len(v['runs'])} runs, not {RUNS}")
    return pages


def goose_files(files, required=False):
    if required and len(files) != RUNS:
        raise Incomplete(f"{len(files)} Goose reports, not {RUNS}: {files}")
    return [goose_md(f) for f in files]


def goose(d, scen, users, required=False):
    files = sorted(glob.glob(f"{d}/goose-{scen}-{users}-run*.md"))
    return goose_files(files, required)


def gmed(runs, name, key):
    vals = [r[name][key] for r in runs if name in r and r[name].get(key) is not None]
    return statistics.median(vals) if vals else None


def gfails(runs, name):
    return sum(r[name]["fails"] for r in runs if name in r)


def f(x, nd=1):
    if x is None:
        return "not measured"
    return f"{x:.{nd}f}"


def errs(pages, page):
    return sum(r["errors"] for r in pages[page]["runs"])


def verdict(parts, unmeasured=()):
    """parts: (component, True met / False missed / None unknown).
    unmeasured: extra notes for components this method cannot measure."""
    missed = [n for n, ok in parts if ok is False]
    unknown = [n for n, ok in parts if ok is None] + list(unmeasured)
    if missed:
        v = "missed (" + ", ".join(missed) + ")"
    elif unknown:
        v = "incomplete"
    else:
        return "met"
    if unknown:
        v += "; not measured: " + ", ".join(unknown)
    return v


def main():
    try:
        tables()
    except Incomplete as e:
        sys.exit(f"incomplete reports: {e}")


def tables():
    d, scale = sys.argv[1], sys.argv[2]
    big = scale.startswith("10 million")
    warm = bench(d, "warm-anonymous", required=True)
    wadm = bench(d, "warm-admin", required=True)
    cold = bench(d, "cold-anonymous", required=True)
    a8 = goose(d, "anonymous", 8, required=True)
    ed = goose(d, "editor", 8, required=True)
    ed_src = "editor, 8 users"
    if all(r["_all"]["count"] == 0 for r in ed):
        files = sorted(glob.glob(f"{d}/goose-editor-8-timeout300-run*.md"))
        ed = goose_files(files, required=True)
        ed_src = "editor, 8 users, `--timeout 300` (the default runs could not start)"
    rows = []

    def row(name, tp50, tp99, tput, mp50, mp99, mtput, nerr, src, tput_note):
        parts = [("p50", mp50 <= tp50 if mp50 is not None else None),
                 ("p99", mp99 <= tp99 if mp99 is not None else None)]
        v = verdict(parts, [tput_note])
        if nerr:
            v += "; errors: timing not trusted until explained"
        rows.append(f"| {name} | {tp50} | {tp99} | {tput} | {f(mp50, 2)} | {f(mp99, 2)} | "
                    f"{f(mtput)} | {nerr} | {v} | {src} |")

    it = warm["item"]
    row("Anonymous warm item page", 8, 25, 400, it["median_ms"], it["p99_ms"],
        gmed(a8, "item", "rps"), errs(warm, "item") + gfails(a8, "item"),
        "`warm-anonymous.json` item; req/s: Goose `item`, anonymous, 8 users",
        "throughput alone (req/s is the mix share)")
    ci = cold["item"]
    row("Anonymous cold item page", 15, 50, 150, ci["median_ms"], ci["p99_ms"], None,
        errs(cold, "item"), "`cold-anonymous.json` item; a cold request runs alone, one at a time",
        "throughput")
    cat = warm["category"]
    row("Gather listing page (tag page)", 15, 150 if big else 60, 150, cat["median_ms"], cat["p99_ms"],
        gmed(a8, "tag", "rps"), errs(warm, "category") + gfails(a8, "tag"),
        "`warm-anonymous.json` category; req/s: Goose `tag`, anonymous, 8 users",
        "throughput alone (req/s is the mix share)")
    adm = wadm["admin"]
    row("Authenticated editor page (admin content list)", 20, 80, 100, adm["median_ms"], adm["p99_ms"],
        gmed(ed, "admin_content", "rps"), errs(wadm, "admin") + gfails(ed, "admin_content"),
        f"`warm-admin.json` admin; req/s: Goose `admin_content`, {ed_src}",
        "throughput alone (req/s is the mix share)")
    row("Item save (authenticated editor)", 40, 150, 50, gmed(ed, "save", "p50"), gmed(ed, "save", "p99"),
        gmed(ed, "save", "rps"), gfails(ed, "save"),
        f"Goose `save`, {ed_src} (form post plus the page it redirects to, to its headers)",
        "throughput alone (req/s is the mix share)")

    print(f"| Scenario | Target p50 ms | Target p99 ms | Target req/s | Measured p50 ms | Measured p99 ms | Measured req/s within its scenario mix | Errors | Result | Source |")
    print("|---|---|---|---|---|---|---|---|---|---|")
    for r in rows:
        print(r)
    print()

    # Concurrency.
    print("| Goose anonymous | users | total req/s | item p50 ms | item p99 ms | failures |")
    print("|---|---|---|---|---|---|")
    tot = {}
    for u in (8, 32, 100):
        rs = goose(d, "anonymous", u, required=True)
        if not rs:
            continue
        tot[u] = statistics.median(r["_all"]["rps"] for r in rs)
        print(f"| anonymous | {u} | {tot[u]:.1f} | {f(gmed(rs, 'item', 'p50'), 0)} | {f(gmed(rs, 'item', 'p99'), 0)} | "
              f"{sum(r['_all']['fails'] for r in rs)} |")
    if 8 in tot and 100 in tot:
        ch = (tot[100] - tot[8]) / tot[8] * 100
        print(f"\nThroughput from 8 to 100 users: {ch:+.0f} percent "
              f"({'within' if abs(ch) <= 20 else 'outside'} the plan's 20 percent).")
    print()

    # Every other bench page.
    print("| Page (scripts/bench.sh) | mode | median ms | p99 ms | errors | report |")
    print("|---|---|---|---|---|---|")
    for name, mode in [("warm-anonymous", "warm"), ("cold-anonymous", "cold"), ("warm-admin", "warm, signed in"),
                       ("cold-admin", "cold, signed in"), ("search", "warm, `--requests 50`")]:
        pages = bench(d, name)
        if not pages:
            continue
        for p, v in sorted(pages.items()):
            print(f"| {p} | {mode} | {v['median_ms']:.2f} | {v['p99_ms']:.2f} | {errs(pages, p)} | `{name}.json` |")
    for path in sorted(glob.glob(f"{d}/*-rerun-*.json")) + sorted(glob.glob(f"{d}/*diagnostic*.json")):
        name = os.path.basename(path)[:-5]
        pages = bench(d, name)
        dd = json.load(open(path))
        for p, v in sorted(pages.items()):
            print(f"| {p} | {dd['label']}, {'cold' if dd['cold'] else 'warm'}, {dd['requests']} requests, "
                  f"{len(v['runs'])} run(s) | {v['median_ms']:.2f} | {v['p99_ms']:.2f} | {errs(pages, p)} | `{name}.json` |")


if __name__ == "__main__":
    main()
