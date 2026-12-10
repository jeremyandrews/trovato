"""Emit a proptest case count for the Lean workflow environment."""

import os

cases = os.environ["REQUESTED_CASES"]
if not cases.isascii() or not cases.isdecimal() or not 1 <= int(cases) <= 4294967295:
    raise SystemExit("The differential test requires a positive 32-bit case count.")
print(f"PROPTEST_CASES={cases}")
