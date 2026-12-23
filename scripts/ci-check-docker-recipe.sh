#!/usr/bin/env bash
#
# The Dockerfile's dependency layer (the `cook` stage) is keyed on the recipe
# its `planner` stage writes, so whatever is in the recipe rebuilds every
# dependency when it changes. cargo-chef lists every target of every workspace
# member in it, test files included, until the planner deletes them first; this
# fails if a new integration test, bench, example or src/bin file changes the
# recipe again (B219b).
#
#   ./scripts/ci-check-docker-recipe.sh [Dockerfile]
#
# It runs the planner stage's own RUN commands on a copy of the workspace's
# manifests and Rust sources, once as they are and once with such files
# added, and compares the recipes. cargo-chef itself takes half a minute to
# compile, so a stand-in answers `cargo chef prepare` with what a recipe is
# made of: every member's targets and dependencies, from `cargo metadata`, and
# Cargo.lock. Needs jq and no network. Bash 3.2 safe.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
dockerfile="${1:-$root/Dockerfile}"
[ -f "$dockerfile" ] && [ -r "$dockerfile" ] || { echo "cannot read $dockerfile" >&2; exit 2; }
command -v jq > /dev/null || { echo "ci-check-docker-recipe.sh: needs jq" >&2; exit 2; }
REAL_CARGO="$(command -v cargo)" || { echo "ci-check-docker-recipe.sh: needs cargo" >&2; exit 2; }
export REAL_CARGO

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# The planner stage's RUN commands, continuation lines joined.
awk '
    toupper($1) == "FROM" { on = (toupper($(NF - 1)) == "AS" && $NF == "planner"); next }
    !on || /^[[:space:]]*#/ { next }
    !more && toupper($1) != "RUN" { next }
    { line = $0
      if (!more) sub(/^[[:space:]]*[Rr][Uu][Nn][[:space:]]+/, "", line)
      more = sub(/\\[[:space:]]*$/, "", line)
      printf "%s%s", line, (more ? " " : "\n") }
' "$dockerfile" > "$work/planner.sh"
grep -q 'cargo chef prepare' "$work/planner.sh" \
    || { echo "$dockerfile: no planner stage that runs cargo chef prepare" >&2; exit 2; }

mkdir "$work/bin" "$work/tree"
cat > "$work/bin/cargo" <<'STANDIN'
#!/usr/bin/env bash
set -euo pipefail
[ "${1:-} ${2:-}" = "chef prepare" ] || { echo "stand-in cargo: only chef prepare, not: $*" >&2; exit 1; }
shift 2
out=recipe.json
while [ "$#" -gt 0 ]; do
    case "$1" in
        (--recipe-path) out="$2"; shift 2 ;;
        (--recipe-path=*) out="${1#*=}"; shift ;;
        (*) echo "stand-in cargo: unknown option to chef prepare: $1" >&2; exit 1 ;;
    esac
done
"$REAL_CARGO" metadata --no-deps --offline --format-version 1 \
    | jq -S --rawfile lock Cargo.lock --arg root "$(pwd -P)/" '{lock: $lock, members: [.packages[]
        | {name, dependencies, features, targets: [.targets[] | {name, kind, src_path}]}]
        | sort_by(.name)} | walk(if type == "string" then ltrimstr($root) else . end)' > "$out"
STANDIN
chmod +x "$work/bin/cargo"

# What the recipe is made from, as it is in the working tree: manifests, the
# lockfile and the Rust files cargo finds targets among. The modules under a
# crate's src are no target, and copying them took most of the check's time.
(cd "$root" && git ls-files --cached --others --exclude-standard -- \
        Cargo.lock rust-toolchain.toml '*Cargo.toml' '*.rs' \
    | awk '!/\.rs$/ || !/\/src\// || /\/src\/(lib|main)\.rs$/ || /\/src\/bin\//' \
    | while IFS= read -r file; do if [ -f "$file" ]; then printf '%s\n' "$file"; fi; done \
    | tar -cf - -T -) | tar -xf - -C "$work/tree"

# recipe <name> <shell command run in the copy first>: writes $work/<name>.json
recipe() {
    rm -rf "${work:?}/run"
    cp -R "$work/tree" "$work/run"
    if ! (cd "$work/run" && sh -ec "$2" && PATH="$work/bin:$PATH" sh -e "$work/planner.sh") > "$work/log" 2>&1; then
        echo "$dockerfile: the planner stage's commands failed ($1):" >&2
        cat "$work/log" >&2
        exit 1
    fi
    [ -s "$work/run/recipe.json" ] || { echo "$dockerfile: the planner stage wrote no recipe.json" >&2; exit 1; }
    cp "$work/run/recipe.json" "$work/$1.json"
}

status=0
recipe unchanged :
added="crates/kernel/tests/zz_recipe_check_test.rs crates/kernel/benches/zz_recipe_check_bench.rs \
crates/kernel/examples/zz_recipe_check_example.rs crates/ci-tools/src/bin/zz_recipe_check_bin.rs"
recipe added "for file in $added; do mkdir -p \"\$(dirname \"\$file\")\" && echo 'fn main() {}' > \"\$file\"; done"
for file in $added; do
    if grep -qF "$file" "$work/added.json"; then
        echo "$dockerfile: adding $file changes the recipe, so it rebuilds the dependency layer (see the planner stage's comment)"
        status=1
    fi
done
if [ "$status" = 0 ] && ! cmp -s "$work/unchanged.json" "$work/added.json"; then
    echo "$dockerfile: adding a test, bench, example or src/bin file changes the recipe, so it rebuilds the dependency layer:"
    diff "$work/unchanged.json" "$work/added.json" | sed -n '1,12s/^/    /p' || true
    status=1
fi

# And the comparison is not blind: a new dependency must change the recipe.
recipe dependency "printf '\n[target.\"cfg(any())\".dependencies]\nzz-recipe-check = \"1\"\n' >> crates/kernel/Cargo.toml"
if cmp -s "$work/unchanged.json" "$work/dependency.json"; then
    echo "$dockerfile: a new dependency does not change the recipe, so the dependency layer would go stale"
    status=1
fi

if [ "$status" = 0 ]; then
    echo "only dependencies and the targets the image needs are in the recipe: $dockerfile"
fi
exit "$status"
