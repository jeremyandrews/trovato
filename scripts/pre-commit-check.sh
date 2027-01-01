#!/usr/bin/env bash
# Pre-commit quality checks — mirrors all CI jobs that don't need infrastructure.
#
# Runs: format, clippy, doc check, unit tests, doc tests
# Skips: integration tests (need Postgres+Redis), coverage, security audit
#
# Usage:
#   ./scripts/pre-commit-check.sh          # all checks
#   ./scripts/pre-commit-check.sh --quick  # fmt + clippy only (fastest, ~30s)
#   ./scripts/pre-commit-check.sh --full   # all checks + release build + WASM plugins
#                                          # + what CI's flake gate selects (printed;
#                                          #   the gate itself runs in CI)

set -euo pipefail

RED='\033[0;31m'
GREEN='\033[0;32m'
NC='\033[0m'

MODE="standard"
if [[ "${1:-}" == "--quick" ]]; then
    MODE="quick"
elif [[ "${1:-}" == "--full" ]]; then
    MODE="full"
fi

FAILED=0

run_check() {
    local label="$1"
    shift
    echo "=== $label ==="
    if "$@" 2>&1; then
        echo -e "${GREEN}OK${NC}"
    else
        echo -e "${RED}FAIL${NC}"
        FAILED=1
    fi
    echo ""
}

# --- Always run: format + clippy (matches CI: Format + Clippy jobs) ---
run_check "Format check" cargo fmt --all -- --check
# No Docker Hub images in CI, and no new Python (matches CI: the Format job;
# B575g, B575u). Both are Rust binaries in crates/ci-tools, built once and
# called directly (scripts/ci-tools-bin.sh, B575ad); a failed build fails both.
# shellcheck source=scripts/ci-tools-bin.sh
. "$(dirname "$0")/ci-tools-bin.sh"
ci_tools_build || true
run_check "No Docker Hub images" "${CI_CHECK_IMAGE_REGISTRIES:-false}"
run_check "No new Python files" "${CI_CHECK_NO_NEW_PYTHON:-false}"
# A workflow that can publish or write runs pinned actions only (matches CI: the
# Infrastructure job; B681).
run_check "Pinned actions" ./scripts/ci-check-pinned-actions.sh
# The tools coverage pending list only loses lines (matches CI: the Format job;
# B624a), against the merge base of HEAD and origin/main.
run_check "Tools coverage pending list never gains a line" "${CI_CHECK_PENDING_LIST:-false}"
# --workspace so the plugin crates are linted too; they are workspace members
# that were not in default-members, so a plain `cargo clippy` skipped them.
run_check "Clippy" cargo clippy --workspace --all-features --all-targets -- -D warnings

if [[ "$MODE" == "quick" ]]; then
    if [[ "$FAILED" -eq 0 ]]; then
        echo -e "${GREEN}All checks passed!${NC}"
    else
        echo -e "${RED}Some checks failed — fix before committing.${NC}"
        exit 1
    fi
    exit 0
fi

# --- Standard: add doc check + unit tests + doc tests ---

# Doc check (matches CI: Doc Check job with RUSTDOCFLAGS="-D warnings")
echo "=== Doc check ==="
if RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --document-private-items 2>&1; then
    echo -e "${GREEN}OK${NC}"
else
    echo -e "${RED}FAIL${NC}"
    FAILED=1
fi
echo ""

run_check "Unit tests" cargo test --all --lib
run_check "Doc tests" cargo test --all --doc
# The expand-then-contract rule for migrations (docs/design/upgrades-and-probes.md
# §3), named on its own so a failure says what it is. Mirrors CI.
run_check "Migration compatibility rule" cargo test --all --lib migration_rule
# The CI timing scripts and the test budget (mirrors CI: the Test job's
# "Test the timing scripts" step). No database, no build.
run_check "CI timing scripts" ./scripts/ci-scripts-test.sh
run_check "CI time budget gates on recorded timings" ./scripts/ci-time-budgets-test.sh
# No time limit, baseline or cap is raised without the owner's approval
# (mirrors CI: the Format job; B575ch). Needs origin/main.
run_check "No raised time limits" ./scripts/ci-check-budget-raises.sh
run_check "Flake hunt script" ./scripts/ci-flake-hunt-test.sh
run_check "Lean install script" ./scripts/ci-lean-install-test.sh
# The flake lint (mirrors CI: the Flake gate job's first step; B575n, in Rust
# since B575v). No database; it builds only crates/ci-tools. The flake gate's
# and the lint's own tests are library tests, run with "Unit tests" above.
run_check "Flake lint" ./scripts/flake-lint.sh
# Every bundled font carries an allowed licence, its checksums and a row in
# static/fonts/LICENCES.md (mirrors CI: the Test job's font licence step).
run_check "Font licences" ./scripts/check-font-licences.sh
# No Rust code writes a fixed path under the system temporary directory, so
# two test processes on one machine never collide (mirrors CI: the Unit tests
# job; B575m). Allowed lines are in scripts/test-temp-paths-allowlist.txt.
run_check "No fixed temp paths" ./scripts/test-temp-paths-check.sh
# No SQL that writes, and no psql, in user facing Markdown (B341): every
# setting the docs ask for has an admin page, a trovato command or a config
# YAML file. The lines that stay are in scripts/docs-no-sql-allowlist.txt.
run_check "No SQL in user docs" ./scripts/docs-no-sql-check.sh
# No mention of Drupal in Trovato docs and user visible strings (B355d). Lines
# that name it as a migrator source are in scripts/docs-no-drupal-allowlist.txt.
run_check "No Drupal in docs" ./scripts/docs-no-drupal-check.sh
# The version and changelog gates (mirrors CI: the Version Step job).
run_check "Release gate scripts" ./scripts/release-scripts-test.sh
# A provenance comment names a release that has shipped or is next, "Added by
# B<n> in X.Y.Z" (mirrors CI: the Version Step job; B486).
run_check "Provenance comments" ./scripts/provenance-check.sh
# deploy/aws (mirrors CI: the Infrastructure job). Needs tofu, kubeconform,
# shellcheck and Docker; said and skipped without them.
if command -v tofu >/dev/null && command -v kubeconform >/dev/null && command -v shellcheck >/dev/null && docker info >/dev/null 2>&1; then
    run_check "Infrastructure (deploy/aws)" ./scripts/ci-infra-check.sh
else
    echo "Skipping the infrastructure checks: tofu, kubeconform, shellcheck and Docker are needed (CI runs them)."
fi

# SQL custom-expr guard (PF-5 durable convention, mirrors CI: SQL Custom-Expr
# Guard job). Ratchets bare `Expr::cust(` sites; a new one must be confirmed
# value-free (else use Expr::cust_with_values) and bump the baseline. Keep
# CUST_BASELINE identical to .github/workflows/ci.yml.
echo "=== SQL custom-expr guard ==="
CUST_BASELINE=22
CUST_COUNT=$(grep -rn --include='*.rs' 'Expr::cust(' crates/ | wc -l | tr -d ' ')
if [[ "$CUST_COUNT" -gt "$CUST_BASELINE" ]]; then
    echo -e "${RED}FAIL${NC}: $CUST_COUNT bare Expr::cust( sites > baseline $CUST_BASELINE."
    echo "Value-bearing custom SQL MUST use Expr::cust_with_values (bound params)."
    echo "If the new site is provably value-free, bump CUST_BASELINE here and in CI."
    FAILED=1
else
    echo -e "${GREEN}OK${NC} ($CUST_COUNT bare Expr::cust( sites, baseline $CUST_BASELINE)"
fi
echo ""

# --- Full: add release build + WASM plugin build ---

if [[ "$MODE" == "full" ]]; then
    run_check "Release build" cargo build -p trovato-kernel --release
    echo "=== WASM plugin build ==="
    # The same list CI builds, from the one script that holds it (B235).
    if ./scripts/ci-build-plugins.sh 2>&1; then
        echo -e "${GREEN}OK${NC}"
    else
        echo -e "${RED}FAIL${NC}"
        FAILED=1
    fi
    echo ""
    # What CI's Flake gate will select for this change, printed, not run:
    # the gate runs on the pull request, and outside CI it runs only a test
    # named to reproduce a failure CI reported (docs/testing-ci.md, "The
    # flake gate").
    run_check "Flake gate selection" ./scripts/flake-gate.sh --select-only
fi

if [[ "$FAILED" -eq 0 ]]; then
    echo -e "${GREEN}All checks passed!${NC}"
else
    echo -e "${RED}Some checks failed — fix before committing.${NC}"
    exit 1
fi
