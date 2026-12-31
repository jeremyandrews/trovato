#!/usr/bin/env bash
#
# The Dockerfile's dependency layer (the `cook` stage) is keyed on the recipe
# its `planner` stage writes, so whatever is in the recipe rebuilds every
# dependency when it changes. cargo-chef lists every target of every workspace
# member in it, test files included, until the planner deletes them first; this
# fails if a new integration test, bench, example, src/bin file or unused
# src/main.rs changes the recipe again (B219b), or if one of the manifest fields
# that only describe a crate (its description, authors, licence and so on) does
# (B575az).
#
#   ./scripts/ci-check-docker-recipe.sh [Dockerfile]
#
# It runs the planner stage's own RUN commands on a copy of the workspace's
# manifests, with an empty file for each Rust file cargo finds a target in: once
# as they are, once with such files added and once with those fields edited, and
# compares the recipes. A dependency, a dependency's version, a feature and a
# profile must each still change it.
#
# With the cargo-chef version the Dockerfile pins on PATH, that is what writes
# them. Without it (CI: it takes a minute to compile there) a stand-in answers
# `cargo chef prepare` with what these edits could change in a recipe: every
# member's targets, descriptive fields, dependencies and features, from `cargo
# metadata`, beside the profiles and Cargo.lock. The last line says which one
# ran. Needs jq. Bash 3.2 safe.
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
profiles="$(awk '/^\[/ { on = /^\[profile\./ } on && !/^[[:space:]]*(#|$)/' Cargo.toml)"
"$REAL_CARGO" metadata --no-deps --offline --format-version 1 \
    | jq -S --rawfile lock Cargo.lock --arg profiles "$profiles" --arg root "$(pwd -P)/" '{lock: $lock, profiles: $profiles, members: [.packages[]
        | {name, description, keywords, categories, homepage, documentation, readme, authors, repository, license, license_file,
           dependencies, features, targets: [.targets[] | {name, kind, src_path}]}]
        | sort_by(.name)} | walk(if type == "string" then ltrimstr($root) else . end)' > "$out"
STANDIN
    chmod +x "$work/bin/cargo"
fi

# What the recipe is made from, as it is in the working tree: manifests and the
# lockfile, and the names of the Rust files cargo finds targets among. Nothing
# reads what is in those files, so each is an empty one. And the script the
# planner stage runs on the manifests. The modules under a
# crate's src are no target.
(cd "$root" && git ls-files --cached --others --exclude-standard -- \
        Cargo.lock rust-toolchain.toml '*Cargo.toml' '*.rs' scripts/docker-recipe-manifests.pl \
    | awk '!/\.rs$/ || !/\/src\// || /\/src\/(lib|main)\.rs$/ || /\/src\/bin\// {
            # One file for each directory of tests, benches or examples: the
            # kernel has over five hundred, all alike to cargo, and copying them
            # was most of the time this takes.
            if (/\.rs$/ && /\/(tests|benches|examples)\/[^\/]*$/ && seen[dir($0)]++) next
            print }
        function dir(path) { sub(/\/[^\/]*$/, "", path); return path }' \
    | while IFS= read -r file; do if [ -f "$file" ]; then printf '%s\n' "$file"; fi; done) > "$work/files"
sed -n "s,/[^/]*\$,,p" "$work/files" | sort -u | tr "\n" "\0" | (cd "$work/tree" && xargs -0 mkdir -p)
grep "\.rs$" "$work/files" | tr "\n" "\0" | (cd "$work/tree" && xargs -0 touch)
# Through a file, not a pipe: the tar of macOS stops reading at the end marker,
# and the one that writes then sometimes fails on the padding after it.
(cd "$root" && grep -v "\.rs$" "$work/files" | tar -cf "$work/tree.tar" -T -)
tar -xf "$work/tree.tar" -C "$work/tree"
# One cargo command before several at once: on a machine without the pinned
# toolchain the first installs it, and rustup cannot do that twice at a time.
(cd "$work/tree" && "$REAL_CARGO" --version) > "$work/log" 2>&1 || { cat "$work/log" >&2; exit 2; }

# add <file>: an empty file in the current directory's copy of the workspace.
add() { mkdir -p "$(dirname "$1")" && : > "$1"; }

# recipe <name> <function run in the copy first>: writes $work/<name>.json, and
# leaves the copy in $work/run.<name>
recipe() {
    local run="$work/run.$1"
    cp -R "$work/tree" "$run"
    (cd "$run" && "$2") || return $?
    if ! (cd "$run" && PATH="$work/bin:$PATH" sh -e "$work/planner.sh") > "$work/log.$1" 2>&1; then
        echo "$dockerfile: the planner stage's commands failed ($1):" >&2
        cat "$work/log.$1" >&2
        return 1
    fi
    [ -s "$run/recipe.json" ] || { echo "$dockerfile: the planner stage wrote no recipe.json" >&2; return 1; }
    cp "$run/recipe.json" "$work/$1.json"
}
# recipes <name> <function> [<name> <function>...]: each, four at a time
recipes() {
    local started=0
    while [ "$#" -gt 0 ]; do
        (recipe "$1" "$2" || echo "$?" > "$work/failed") &
        shift 2
        started=$((started + 1))
        if [ $((started % 4)) = 0 ]; then wait; fi
    done
    wait
    if [ -f "$work/failed" ]; then exit "$(cat "$work/failed")"; fi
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
added="crates/kernel/tests/zz_recipe_check_test.rs crates/kernel/benches/zz_recipe_check_bench.rs \
crates/kernel/examples/zz_recipe_check_example.rs crates/ci-tools/src/bin/zz_recipe_check_bin.rs \
crates/ci-tools/src/main.rs"
add_targets() { local file; for file in $added; do add "$file"; done; }
recipes unchanged odd_paths added add_targets
for file in a/tests/kept.rs b/tests/kept.rs; do
    if [ ! -f "$work/run.unchanged/$file" ]; then
        echo "$dockerfile: the planner stage deletes $file, a piece of another path: it splits the paths it finds"
        status=1
    fi
done
# Only a planner that deletes test targets at all has to find these.
if [ ! -d "$work/run.unchanged/crates/kernel/tests" ]; then
    for file in "crates/zz a/zz_split b/tests/gone.rs" "crates/zz[r]/tests/gone.rs"; do
        if [ -f "$work/run.unchanged/$file" ]; then
            echo "$dockerfile: the planner stage leaves $file: it splits or expands the paths it finds"
            status=1
        fi
    done
fi
if ! cmp -s "$work/unchanged.json" "$work/added.json"; then
    status=1
    # Each on its own, to name the ones that do it.
    for file in $added; do
        add_one() { add "$file"; }
        recipes "one-${file//\//-}" add_one
        cmp -s "$work/unchanged.json" "$work/one-${file//\//-}.json" \
            || echo "$dockerfile: adding $file changes the recipe, so it rebuilds the dependency layer (see the planner stage's comment)"
    done
fi

# The fields that only describe a crate. set_field <field> <manifest> <table>
# writes the field in that table, in place of the one line it may have there.
fields="description keywords categories homepage documentation readme authors repository license license-file"
set_field() {
    local value='"zz recipe check"'
    case "$1" in (keywords|categories|authors) value='["zz recipe", "check"]' ;; esac
    awk -v field="$1" -v value="$value" -v table="[$3]" '
        /^\[/ { on = ($0 == table) }
        on && match($0, "^" field "(\\.workspace)? *=") { next }
        { print }
        $0 == table { print field " = " value }' "$2" > "$2.new"
    mv "$2.new" "$2"
    grep -q "zz recipe" "$2" || { echo "ci-check-docker-recipe.sh: no [$3] in $2" >&2; exit 2; }
}
edit_field() { set_field "$1" crates/kernel/Cargo.toml package; set_field "$1" Cargo.toml workspace.package; }
edit_fields() { local field; for field in $fields; do edit_field "$field"; done; }
# And one plugin's in the other spellings TOML has, with text in them that looks
# like a table and like the end of an array.
spell_fields() {
    local manifest=plugins/trovato_media/Cargo.toml
    grep -vE '^(description|license\.workspace) *=' "$manifest" > "$manifest.new"
    awk '{ print } $0 == "[package]" { while ((getline line < "/dev/stdin") > 0) print line }' "$manifest.new" > "$manifest" <<'TOML'
  description = 'zz recipe check'
authors = [
    "zz # ] recipe", # check ]
    'check',
]
keywords=["zz"]
"homepage" = """
[dependencies]
zz = "recipe \""""
license . workspace = true # check
TOML
    printf '\n [ package . repository ]\n workspace = true\n' >> "$manifest"
    grep -q "zz recipe" "$manifest" || { echo "ci-check-docker-recipe.sh: no [package] in $manifest" >&2; exit 2; }
}
as_is() { :; }
recipes spelled spell_fields left as_is described edit_fields
if ! cmp -s "$work/unchanged.json" "$work/spelled.json"; then
    echo "$dockerfile: a descriptive field that is indented, in single quotes, on several lines or in a table of its own changes the recipe, so editing it rebuilds the dependency layer"
    status=1
fi
# Whatever way the manifests in the tree write them, cargo finds none after the
# planner's commands.
left="$(cd "$work/run.left" && "$REAL_CARGO" metadata --no-deps --offline --format-version 1 | jq -r '.packages[]
    | . as $p | ("description", "keywords", "categories", "homepage", "documentation", "readme", "authors", "repository", "license", "license_file")
    | select($p[.] != null and $p[.] != []) | "\($p.name): \(.)"')"
if [ -n "$left" ]; then
    echo "$dockerfile: the planner stage leaves descriptive fields in the manifests, so editing one rebuilds the dependency layer: $(printf '%s' "$left" | head -5 | tr '\n' ' ')"
    status=1
fi
if ! cmp -s "$work/unchanged.json" "$work/described.json"; then
    status=1
    probes=""
    for field in $fields; do
        eval "edit_$(printf %s "$field" | tr - _)() { edit_field $field; }"
        probes="$probes $field edit_$(printf %s "$field" | tr - _)"
    done
    # shellcheck disable=SC2086 # a built-up argument list
    recipes $probes
    for field in $fields; do
        cmp -s "$work/unchanged.json" "$work/$field.json" && continue
        echo "$dockerfile: editing a manifest's $field changes the recipe, so it rebuilds the dependency layer (see the planner stage's comment)"
    done
fi

# And the comparison is not blind: what a dependency is built from must change
# the recipe. Each edit is one Cargo.lock allows as it is, so that the real
# cargo-chef can resolve it. The feature has the name of a descriptive field: the
# planner must delete those from their own tables alone.
kernel=crates/kernel/Cargo.toml
add_dependency() { printf '\n[target."cfg(any())".dependencies]\nserde = "1"\n' >> "$kernel"; }
edit_tempfile() {
    grep -q '^tempfile = "3"$' "$kernel" || { echo "ci-check-docker-recipe.sh: no tempfile = \"3\" in $kernel to edit" >&2; exit 2; }
    sed "s/^tempfile = \"3\"\$/tempfile = $1/" "$kernel" > "$kernel.new" && mv "$kernel.new" "$kernel"
}
change_version() { edit_tempfile '"3.0"'; }
add_dependency_feature() { edit_tempfile '{ version = "3", features = ["nightly"] }'; }
add_feature() { printf '\n[features]\nreadme = []\n' >> crates/money/Cargo.toml; }
# The same with its table's header indented, right after [package].
add_indented_feature() {
    awk '/^\[lints\]/ { print "  [features]\nreadme = []" } { print }' crates/money/Cargo.toml > new && mv new crates/money/Cargo.toml
    grep -q '^  \[features\]' crates/money/Cargo.toml || { echo "ci-check-docker-recipe.sh: no [lints] in crates/money/Cargo.toml" >&2; exit 2; }
}
add_profile() { printf '\n[profile.release.package.serde]\nopt-level = 1\n' >> Cargo.toml; }
edits="add_dependency change_version add_dependency_feature add_feature add_indented_feature add_profile"
pairs=""
for edit in $edits; do pairs="$pairs $edit $edit"; done
# shellcheck disable=SC2086 # a built-up argument list
recipes $pairs
for edit in $edits; do
    if cmp -s "$work/unchanged.json" "$work/$edit.json"; then
        echo "$dockerfile: what $edit does to a manifest does not change the recipe, so the dependency layer would go stale"
        status=1
    fi
done

if [ "$status" = 0 ]; then
    echo "a new test, bench, example or unused binary, or a manifest's description, leaves the recipe as it is: $dockerfile (recipes from $writer)"
fi
exit "$status"
