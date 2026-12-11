#!/usr/bin/env python3
"""B5: BASELINE.md tables for one scale point, read from its committed reports.

Usage: tables.py <results dir for one scale point> <scale label>
scripts/bench.sh figures come from its JSON (`median_ms`, `p99_ms`: the median
over the runs of each run's median and p99). Goose figures come from Goose's
own Markdown report of each run (50%ile, 99%ile, RPS), median over the runs.
"""
import glob
import json
import os
import statistics
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from summarize import goose_md  # noqa: E402


def bench(d, name):
    p = f"{d}/{name}.json"
    if not os.path.exists(p):
        return None
    return json.load(open(p))["pages"]


def goose(d, scen, users):
    files = sorted(glob.glob(f"{d}/goose-{scen}-{users}-run*.md"))
    return [goose_md(f) for f in files]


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


def verdict(parts):
    missed = [n for n, ok in parts if ok is False]
    if not missed:
        return "met"
    return "missed (" + ", ".join(missed) + ")"


def main():
    d, scale = sys.argv[1], sys.argv[2]
    big = scale.startswith("10 million")
    warm = bench(d, "warm-anonymous")
    wadm = bench(d, "warm-admin")
    cold = bench(d, "cold-anonymous")
    a8 = goose(d, "anonymous", 8)
    ed = goose(d, "editor", 8)
    ed_src = "editor, 8 users"
    if ed and all(r["_all"]["count"] == 0 for r in ed):
        files = sorted(glob.glob(f"{d}/goose-editor-8-timeout300-run*.md"))
        ed = [goose_md(f) for f in files]
        ed_src = "editor, 8 users, `--timeout 300` (the default runs could not start)"
    rows = []

    def row(name, tp50, tp99, tput, mp50, mp99, mtput, nerr, src):
        parts = [("p50", mp50 <= tp50 if mp50 is not None else None),
                 ("p99", mp99 <= tp99 if mp99 is not None else None),
                 ("throughput", mtput >= tput if mtput is not None else None)]
        if mp50 is None and mp99 is None:
            parts = [("not measured", False)]
        v = verdict(parts)
        if nerr:
            v += "; errors: timing not trusted until explained"
        rows.append(f"| {name} | {tp50} | {tp99} | {tput} | {f(mp50, 2)} | {f(mp99, 2)} | "
                    f"{f(mtput)} | {nerr} | {v} | {src} |")

    it = warm["item"]
    row("Anonymous warm item page", 8, 25, 400, it["median_ms"], it["p99_ms"],
        gmed(a8, "item", "rps"), errs(warm, "item") + gfails(a8, "item"),
        "`warm-anonymous.json` item; req/s: Goose `item`, anonymous, 8 users")
    ci = cold["item"]
    row("Anonymous cold item page", 15, 50, 150, ci["median_ms"], ci["p99_ms"], None,
        errs(cold, "item"), "`cold-anonymous.json` item; req/s not measurable: a cold request runs alone")
    cat = warm["category"]
    row("Gather listing page (tag page)", 15, 150 if big else 60, 150, cat["median_ms"], cat["p99_ms"],
        gmed(a8, "tag", "rps"), errs(warm, "category") + gfails(a8, "tag"),
        "`warm-anonymous.json` category; req/s: Goose `tag`, anonymous, 8 users")
    adm = wadm["admin"]
    row("Authenticated editor page (admin content list)", 20, 80, 100, adm["median_ms"], adm["p99_ms"],
        gmed(ed, "admin_content", "rps"), errs(wadm, "admin") + gfails(ed, "admin_content"),
        f"`warm-admin.json` admin; req/s: Goose `admin_content`, {ed_src}")
    row("Item save (authenticated editor)", 40, 150, 50, gmed(ed, "save", "p50"), gmed(ed, "save", "p99"),
        gmed(ed, "save", "rps"), gfails(ed, "save"),
        f"Goose `save`, {ed_src} (form post plus the page it redirects to, to its headers)")

    print(f"| Scenario | Target p50 ms | Target p99 ms | Target req/s | Measured p50 ms | Measured p99 ms | Measured req/s | Errors | Result | Source |")
    print("|---|---|---|---|---|---|---|---|---|---|")
    for r in rows:
        print(r)
    print()

    # Concurrency.
    print("| Goose anonymous | users | total req/s | item p50 ms | item p99 ms | failures |")
    print("|---|---|---|---|---|---|")
    tot = {}
    for u in (8, 32, 100):
        rs = goose(d, "anonymous", u)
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
