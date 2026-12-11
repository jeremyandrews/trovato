#!/usr/bin/env python3
"""Tests for tables.py: verdicts and the completeness check."""
import json
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import tables  # noqa: E402


class Verdict(unittest.TestCase):
    def test_unknown_component_is_never_met(self):
        self.assertEqual(tables.verdict([("p50", True), ("p99", True)], ["throughput"]),
                         "incomplete; not measured: throughput")
        self.assertEqual(tables.verdict([("p50", True), ("p99", None)]), "incomplete; not measured: p99")

    def test_missed_names_what_was_not_measured(self):
        self.assertEqual(tables.verdict([("p50", False), ("p99", True)], ["throughput"]),
                         "missed (p50); not measured: throughput")

    def test_met(self):
        self.assertEqual(tables.verdict([("p50", True), ("p99", True)]), "met")


class Completeness(unittest.TestCase):
    def test_bench_report_with_fewer_runs_is_rejected(self):
        with tempfile.TemporaryDirectory() as d:
            run = {"median_ms": 1.0, "p99_ms": 2.0, "errors": 0}
            json.dump({"pages": {"item": {"median_ms": 1.0, "p99_ms": 2.0, "runs": [run, run]}}},
                      open(f"{d}/warm-anonymous.json", "w"))
            with self.assertRaises(tables.Incomplete):
                tables.bench(d, "warm-anonymous", required=True)
            self.assertIsNotNone(tables.bench(d, "warm-anonymous"))

    def test_missing_report_is_rejected(self):
        with tempfile.TemporaryDirectory() as d:
            with self.assertRaises(tables.Incomplete):
                tables.bench(d, "warm-admin", required=True)

    def test_goose_runs_must_be_three(self):
        with self.assertRaises(tables.Incomplete):
            tables.goose_files(["only-one.md"], required=True)


if __name__ == "__main__":
    unittest.main()
