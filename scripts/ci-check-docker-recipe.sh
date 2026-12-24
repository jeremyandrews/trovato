#!/usr/bin/env bash
#
# The Dockerfile's dependency layer (the `cook` stage) is keyed on the recipe
# its `planner` stage writes, so whatever is in the recipe rebuilds every
# dependency when it changes. cargo-chef lists every target of every workspace
# member in it, test files included, until the planner deletes them first; this
# fails if a new integration test, bench, example, src/bin file or unused
# src/main.rs changes the recipe again (B219b).
#
#   ./scripts/ci-check-docker-recipe.sh [Dockerfile]
#
# It runs the planner stage's own RUN commands on a copy of the workspace's
# manifests, with an empty file for each Rust file cargo finds a target in: once
# as they are and once with such files added, and compares the recipes.
#
# With the cargo-chef version the Dockerfile pins on PATH, that is what writes
# them. Without it (CI: it takes a minute to compile there) a stand-in answers
# `cargo chef prepare` with what a new source file could change in a recipe:
# every member's targets, from `cargo metadata`, beside its dependencies and
# Cargo.lock. The last line says which one ran. Needs jq. Bash 3.2 safe.
# shellcheck disable=SC2329 # recipe() calls the functions it is handed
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
pinned="$(sed -n 's/^RUN cargo install cargo-chef --version \([0-9.]*\).*/\1/p' "$root/Dockerfile")"
if [ -n "$pinned" ] && [ "$(cargo-chef --version 2> /dev/null || true)" = "cargo-chef $pinned" ]; then
    writer="cargo-chef $pinned"
else
    writer="the stand-in for cargo-chef"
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
fi

# What the recipe is made from, as it is in the working tree: manifests and the
# lockfile, and the names of the Rust files cargo finds targets among. Nothing
# reads what is in those files, so each is an empty one. The modules under a
# crate's src are no target.
(cd "$root" && git ls-files --cached --others --exclude-standard -- \
        Cargo.lock rust-toolchain.toml '*Cargo.toml' '*.rs' \
    | awk '!/\.rs$/ || !/\/src\// || /\/src\/(lib|main)\.rs$/ || /\/src\/bin\//' \
    | while IFS= read -r file; do if [ -f "$file" ]; then printf '%s\n' "$file"; fi; done) > "$work/files"
sed -n "s,/[^/]*\$,,p" "$work/files" | sort -u | tr "\n" "\0" | (cd "$work/tree" && xargs -0 mkdir -p)
grep "\.rs$" "$work/files" | tr "\n" "\0" | (cd "$work/tree" && xargs -0 touch)
(cd "$root" && grep -v "\.rs$" "$work/files" | tar -cf - -T -) | tar -xf - -C "$work/tree"

# add <file>: an empty file in the current directory's copy of the workspace.
add() { mkdir -p "$(dirname "$1")" && : > "$1"; }

# recipe <name> <function run in the copy first>: writes $work/<name>.json
recipe() {
    rm -rf "${work:?}/run"
    cp -R "$work/tree" "$work/run"
    (cd "$work/run" && "$2")
    if ! (cd "$work/run" && PATH="$work/bin:$PATH" sh -e "$work/planner.sh") > "$work/log" 2>&1; then
        echo "$dockerfile: the planner stage's commands failed ($1):" >&2
        cat "$work/log" >&2
        exit 1
    fi
    [ -s "$work/run/recipe.json" ] || { echo "$dockerfile: the planner stage wrote no recipe.json" >&2; exit 1; }
    cp "$work/run/recipe.json" "$work/$1.json"
}

status=0

# As it is, but for two crates outside the workspace whose names a shell would
# take apart: one splits at its spaces into paths that name other directories,
# one is a pattern that matches its neighbour. The planner must delete those
# crates' tests, and nothing beside no Cargo.toml.
odd_paths() {
    add "crates/zz a/zz_split b/Cargo.toml"
    add "crates/zz a/zz_split b/tests/gone.rs"
    add "a/tests/kept.rs"
    add "b/tests/kept.rs"
    add "crates/zz[r]/Cargo.toml"
    add "crates/zz[r]/tests/gone.rs"
    add "crates/zzr/Cargo.toml"
}
recipe unchanged odd_paths
for file in a/tests/kept.rs b/tests/kept.rs; do
    if [ ! -f "$work/run/$file" ]; then
        echo "$dockerfile: the planner stage deletes $file, a piece of another path: it splits the paths it finds"
        status=1
    fi
done
# Only a planner that deletes test targets at all has to find these.
if [ ! -d "$work/run/crates/kernel/tests" ]; then
    for file in "crates/zz a/zz_split b/tests/gone.rs" "crates/zz[r]/tests/gone.rs"; do
        if [ -f "$work/run/$file" ]; then
            echo "$dockerfile: the planner stage leaves $file: it splits or expands the paths it finds"
            status=1
        fi
    done
fi

added="crates/kernel/tests/zz_recipe_check_test.rs crates/kernel/benches/zz_recipe_check_bench.rs \
crates/kernel/examples/zz_recipe_check_example.rs crates/ci-tools/src/bin/zz_recipe_check_bin.rs \
crates/ci-tools/src/main.rs"
add_targets() { local file; for file in $added; do add "$file"; done; }
recipe added add_targets
if ! cmp -s "$work/unchanged.json" "$work/added.json"; then
    status=1
    # Each on its own, to name the ones that do it.
    for file in $added; do
        add_one() { add "$file"; }
        recipe one add_one
        cmp -s "$work/unchanged.json" "$work/one.json" \
            || echo "$dockerfile: adding $file changes the recipe, so it rebuilds the dependency layer (see the planner stage's comment)"
    done
fi

# And the comparison is not blind: a dependency must change the recipe. One the
# lockfile has already, so that the real cargo-chef can resolve it.
add_dependency() { printf '\n[target."cfg(any())".dependencies]\nserde = "1"\n' >> crates/kernel/Cargo.toml; }
recipe dependency add_dependency
if cmp -s "$work/unchanged.json" "$work/dependency.json"; then
    echo "$dockerfile: a new dependency does not change the recipe, so the dependency layer would go stale"
    status=1
fi

if [ "$status" = 0 ]; then
    echo "a new test, bench, example or unused binary leaves the recipe as it is: $dockerfile (recipes from $writer)"
fi
exit "$status"
