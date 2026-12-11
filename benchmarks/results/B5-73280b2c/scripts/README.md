# B5 measurement scripts

These ran the baseline in `docs/performance/BASELINE.md`, inside the bench
pod's workbench container (`measure.sh`, `gen.sh`, `perftest.sh`) or from
the Mac that drove it (`quiet.sh`, `neighbor.sh`, through `k` and `wb`).
`tables.py` and `summarize.py` build the tables from the committed reports.

Tests: `bash test_scripts.sh` (stubs for psql, cargo, curl, kubectl and the
server; runs `test_tables.py` too).

## Changed after the run

The scripts exactly as they ran are at commit `8eb043e2`. Since then:

- `quiet.sh` reads pods as structured data, with the node from
  `spec.nodeName`. As run it read the columns of `kubectl get pods -o wide`,
  which a restarted pod's RESTARTS cell ("8 (36d ago)") shifts, so it could
  miss a pod on `kw1`; `../node-placement.txt` shows from the cluster's
  metrics that none was there. It now also refuses a Minecraft pod on
  `kw1`, and a failed query or a missing CPU sample is an error (exit 2),
  never quiet.
- `neighbor.sh` fails when Prometheus returns nothing.
- `k` and `wb`, the wrappers both call, are committed; `k` always passes
  `--kubeconfig ~/.kube/ks1.yaml`, and `KS1_SERVER` points it at a local
  forwarder.
- `measure.sh` stops when the feed or the tag page answers anything but 200
  before timing (every start in the run logs answered 200), and its rerun
  step includes search.
- `perftest.sh` and `gen.sh` exit with the status of the test or the
  generator; `gen.sh` accepts only the three B5 databases and never
  generates into one it could not create.
- `tables.py` refuses a report set with fewer than three runs, names a
  target it could not measure instead of counting it as met, and no longer
  judges throughput from a page's share of a Goose mix.
- `summarize.py` lost a Goose JSON reader nothing called.
