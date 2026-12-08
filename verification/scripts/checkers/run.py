"""Run from the verification directory, under lake env, after lake build."""

import json
import re
import subprocess
import sys
import tempfile
import time
from pathlib import Path


def checked(args, **kwargs):
    result = subprocess.run(args, stderr=subprocess.PIPE, **kwargs)
    if result.stderr:
        sys.stderr.buffer.write(result.stderr)
    if result.returncode:
        exhausted = re.search(rb"out of (fuel|time)|timeout|maximum number of heartbeats", result.stderr, re.I)
        outcome = "resource limit" if exhausted else "checker failure"
        raise SystemExit(f"{outcome}: {args[0]} exited {result.returncode}")
    return result


def rejected_declaration(export, checker, config):
    """Locate the first rejected declaration in the dependency ordered export."""
    ends = []
    names = {0: ""}
    export.seek(0)
    while line := export.readline():
        entry = json.loads(line)
        if "in" in entry:
            part = entry.get("str") or entry.get("num")
            prefix = names[part["pre"]]
            names[entry["in"]] = ".".join(filter(None, [prefix, str(part.get("str", part.get("i")))]))
        for kind in ("axiom", "def", "thm", "opaque", "inductive", "quot"):
            if kind in entry:
                data = entry[kind]
                if kind == "inductive":
                    label = ", ".join(names[t["name"]] for t in data["types"])
                else:
                    label = names[data["name"]] if isinstance(data, dict) and "name" in data else kind
                ends.append((export.tell(), label))
                break
    if not ends:
        return "no declaration in export"
    lo, hi = 0, len(ends) - 1
    while lo < hi:
        mid = (lo + hi) // 2
        export.seek(0)
        candidate = subprocess.run([checker, config], input=export.read(ends[mid][0]), capture_output=True)
        if candidate.returncode:
            hi = mid
        else:
            lo = mid + 1
    return ends[lo][1]


def main():
    binaries = Path(sys.argv[1]).resolve()
    mode = sys.argv[2]
    start = time.monotonic()
    if mode == "replay":
        lib = Path(".lake/build/lib/lean")
        modules = [lib / "Trovato.olean", *sorted((lib / "Trovato").rglob("*.olean"))]
        for module in modules:
            name = ".".join(module.relative_to(lib).with_suffix("").parts)
            checked([binaries / "replay", name])
    elif mode == "nanoda":
        roots = checked(["lean", "scripts/checkers/export_proofs.lean"], stdout=subprocess.PIPE).stdout.decode().splitlines()
        if not roots:
            raise SystemExit("no theorems to check")
        print(f"Exporting {len(roots)} theorem roots with their dependencies", flush=True)
        with tempfile.TemporaryFile() as export:
            checked([binaries / "exporter", "Trovato", "--", *roots], stdout=export)
            export.seek(0)
            checker = binaries / "nanoda_bin"
            config = "scripts/checkers/nanoda.json"
            result = subprocess.run([checker, config], stdin=export, stderr=subprocess.PIPE)
            if result.returncode:
                sys.stderr.buffer.write(result.stderr)
                if re.search(rb"out of (fuel|time)|timeout|stack overflow", result.stderr, re.I):
                    raise SystemExit("nanoda resource limit")
                name = rejected_declaration(export, checker, config)
                raise SystemExit(f"nanoda rejected export at {name} (exit {result.returncode})")
    else:
        raise SystemExit(f"unknown checker {mode}")
    print(f"{mode} completed in {time.monotonic() - start:.2f} seconds")


if __name__ == "__main__":
    main()
