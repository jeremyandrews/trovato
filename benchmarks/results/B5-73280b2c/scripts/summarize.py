#!/usr/bin/env python3
"""B5: summarize one scale point's reports into Markdown tables.

Usage: summarize.py <results dir for one scale point>
Reads scripts/bench.sh JSON reports and Goose JSON reports; prints tables.
"""
import glob
import re
import json
import os
import statistics
import sys


def bench(path):
    if not os.path.exists(path):
        return {}
    d = json.load(open(path))
    out = {}
    for page, v in d["pages"].items():
        out[page] = {
            "median": v["median_ms"],
            "p99": v["p99_ms"],
            "errors": sum(r["errors"] for r in v["runs"]),
            "runs": [(r["median_ms"], r["p99_ms"], r["errors"]) for r in v["runs"]],
        }
    return out


def pct(hist, q):
    """Percentile q (0..1) from Goose's times_us histogram, in ms."""
    items = sorted((int(k), c) for k, c in hist.items())
    total = sum(c for _, c in items)
    want = q * total
    seen = 0
    for us, c in items:
        seen += c
        if seen >= want:
            return us / 1000.0
    return items[-1][0] / 1000.0


def goose(path):
    d = json.load(open(path))
    dur = d["raw_metrics"]["duration"]
    out = {}
    agg = 0
    for key, r in d["raw_metrics"]["requests"].items():
        name = r["path"]
        hist = r["raw_data"]["times_us"]
        n = r["success_count"] + r["fail_count"]
        agg += n
        out[name] = {
            "count": n,
            "fails": r["fail_count"],
            "codes": r["status_code_counts"],
            "rps": n / dur,
            "p50": pct(hist, 0.50),
            "p99": pct(hist, 0.99),
        }
    out["_all"] = {"rps": agg / dur, "count": agg, "duration": dur,
                   "fails": sum(v["fails"] for k, v in out.items() if k != "_all")}
    return out


def goose_md(path):
    """Goose's own Markdown report: per name, requests, fails, RPS, p50, p99."""
    out = {}
    section = None
    for line in open(path):
        if line.startswith("## "):
            section = line.strip()
            continue
        cells = [c.strip() for c in line.strip().strip("|").split("|")]
        if len(cells) < 3 or cells[1] in ("Name", "----") or set(cells[1]) <= set("-: "):
            continue
        name = cells[1] or "Aggregated"
        if name.startswith("\u2514"):  # Goose's per status code sub-row
            continue
        num = lambda x: float(x.replace(",", ""))
        if section == "## Request Metrics":
            out.setdefault(name, {}).update(count=int(num(cells[2])), fails=int(num(cells[3])), rps=num(cells[7]))
        elif section == "## Response Time Metrics":
            out.setdefault(name, {}).update(p50=num(cells[2]), p99=num(cells[8]))
        elif section == "## Status Code Metrics" and name in out:
            out[name]["codes"] = cells[2]
    agg = out.pop("Aggregated", None)
    if agg is None:  # a run that made no request (its scenario could not start)
        out["_all"] = {"rps": 0.0, "count": 0, "fails": 0, "duration": 120, "p50": None, "p99": None}
        return out
    out["_all"] = {"rps": agg["rps"], "count": agg["count"], "fails": agg["fails"], "duration": 120,
                   "p50": agg.get("p50"), "p99": agg.get("p99")}
    return out


def goose_runs(dirpath, scenario, users):
    files = sorted(glob.glob(f"{dirpath}/goose-{scenario}-{users}-run*.md"))
    return [goose_md(f) for f in files], files


def med(xs):
    return statistics.median(xs) if xs else float("nan")


def goose_summary(runs, name):
    vals = [r[name] for r in runs if name in r]
    if not vals:
        return None
    return {
        "p50": med([v["p50"] for v in vals]),
        "p99": med([v["p99"] for v in vals]),
        "rps": med([v["rps"] for v in vals]),
        "fails": sum(v["fails"] for v in vals),
        "count": sum(v["count"] for v in vals),
        "runs": [(v["p50"], v["p99"], v["rps"], v["fails"]) for v in vals],
    }


def main():
    d = sys.argv[1]
    print(f"# {d}\n")
    for f in ["warm-anonymous", "warm-admin", "cold-anonymous", "cold-admin", "search"] + \
            sorted(os.path.basename(x)[:-5] for x in glob.glob(f"{d}/*-rerun-*.json")):
        b = bench(f"{d}/{f}.json")
        if not b:
            continue
        print(f"## bench {f}")
        for p, v in sorted(b.items()):
            runs = ", ".join(f"{m:.2f}/{q:.2f}/{e}" for m, q, e in v["runs"])
            print(f"- {p}: median {v['median']:.2f} p99 {v['p99']:.2f} errors {v['errors']} (runs {runs})")
        print()
    for scen, users in [("anonymous", 8), ("anonymous", 32), ("anonymous", 100), ("editor", 8)]:
        runs, files = goose_runs(d, scen, users)
        if not runs:
            continue
        print(f"## goose {scen} {users} users ({len(runs)} runs)")
        names = sorted(set(k for r in runs for k in r if k != "_all"))
        for n in names:
            s = goose_summary(runs, n)
            rr = ", ".join(f"{a:.1f}/{b:.1f}/{c:.1f}rps/{e}f" for a, b, c, e in s["runs"])
            print(f"- {n}: p50 {s['p50']:.1f} p99 {s['p99']:.1f} rps {s['rps']:.1f} fails {s['fails']} of {s['count']} (runs {rr})")
        alls = [r["_all"] for r in runs]
        print(f"- ALL: rps median {med([a['rps'] for a in alls]):.1f} (runs {', '.join(f'{a['rps']:.1f}' for a in alls)}) fails {sum(a['fails'] for a in alls)} duration {alls[0]['duration']}")
        for i, r in enumerate(runs, 1):
            bad = {n: v.get("codes") for n, v in r.items() if n != "_all" and v.get("codes") and not (v["codes"].count("[") == 1 and v["codes"].endswith("[200]"))}
            if bad:
                print(f"- run {i} status codes other than 200: {bad}")
        print()


if __name__ == "__main__":
    main()
