#!/bin/sh
#
# The test pyramid census (B439): every test in the workspace, its kind and
# what it uses, read from the source. It builds nothing and needs no
# database; docs/testing-pyramid.md has what it measured and why.
#
#   ./scripts/test-pyramid-report.sh <csv out>
#   ROOT=<tree> WEIGHTS=<file> ./scripts/test-pyramid-report.sh <csv out>
#
# It prints a summary table and writes one CSV row per test:
#
#   package,target,kind,test,uses,scope,touches,common,weight_s,file
#
# Where the tests are. The packages are the `members` of the root
# Cargo.toml's [workspace], a glob such as `crates/*` expanded to the
# directories holding a Cargo.toml (or the root package alone). For each package:
#   lib          src/lib.rs (or `[lib] path`), unless `[lib] test = false`
#   doc          the same tree, unless `[lib] doctest = false` or the
#                `crate-type` has no lib, rlib or proc-macro (a cdylib
#                plugin has no doc tests)
#   bin          src/main.rs, src/bin/*.rs and src/bin/*/main.rs
#   integration  tests/*.rs and tests/*/main.rs, one target each, and each
#                `[[test]]` that names a path elsewhere
# From each target's root file the script follows every `mod <name>;`
# (to <dir>/<name>.rs or <dir>/<name>/mod.rs, or `#[path = "..."]`), as
# rustc does, so a module that both lib.rs and main.rs declare is counted in
# both targets, as cargo runs it in both. `#[cfg(...)]` on a module is not
# evaluated: a feature-gated module is counted.
#
# What is a test. A `fn` after a `#[test]`, `#[tokio::test]` or
# `#[tokio::test(...)]` attribute (inside `proptest! {}` too), named by its
# module path as `cargo test -- --list` names it. A doc test is a fenced code
# block in a `///` or `//!` comment whose info string is empty or only
# rust, ignore, no_run, should_panic, compile_fail, test_harness or
# edition*; it is named <file>:<line>.
#
# What a test uses (the `uses` column), from the text of the test function
# and of every test-only function it calls, by name, to any depth: in a
# test target any function of the target (a helper in a sibling module
# too; two helpers of one name are merged), in a library or binary only a
# `#[cfg(test)]` function of the same file. A method call (`.name(`) is not
# followed.
# Comments are dropped first; string literals are kept, so an env var name
# in quotes counts. The first that matches wins:
#   http      `.request(`, `request_with_cookies(`, `.login(`,
#             `create_and_login_user(`, `create_and_login_admin(`,
#             `.oneshot(`, `RecoveryVisit::`,
#             `.visit(`, `.visit_with(`: a request through the
#             app's router (TestApp, PerfSite, the recovery visit)
#   services  `shared_app(`, `TestApp`, `TestContext`, `PerfSite`,
#             `shared_site(`, `ensure_database_migrated`, `ScratchDb`,
#             `database_url(`, `redis_url(`, `var("DATABASE_URL"`, `var("REDIS_URL"`,
#             `PgPool::connect(`, `.connect(`, `redis::Client`,
#             `PluginRuntime`, `item_service_with_ref_plugin(`, `wasmtime`,
#             `SmtpSink`, `S3Config`, `fake_s3::`,
#             `CARGO_BIN_EXE_`: a common:: fixture or
#             other handle on Postgres, Redis, the WASM host, an S3 store,
#             a socket or the kernel binary run as a process.
#             `connect_lazy(` alone is not one: a lazy pool never connects.
#   none      neither
# The scope follows from it: http is end to end, services is integration,
# none is unit, except that a `none` test that touches the filesystem, a
# process or a socket is integration. Doc tests are unit. The `touches`
# column marks what it touches: fs (`fs::`, `tempfile`, `TempDir`,
# `tempdir`, `project_root(`, `repo_root(`), process (`Command::new`) and
# net (`TcpListener`, `TcpStream`).
#
# `common` is yes for an integration target that declares `mod common;`.
# `weight_s` is the target's line in the weights file (.config/ci-test-weights.txt,
# both passes on CI); empty when the target is not listed there (it runs at
# @default).
#
# POSIX sh and awk only. Tested by scripts/ci-scripts-test.sh.
set -eu
LC_ALL=C
export LC_ALL

[ $# -eq 1 ] || { echo "usage: $0 <csv out>" >&2; exit 2; }
OUT=$1
ROOT=${ROOT:-$(cd "$(dirname "$0")/.." && pwd)}
WEIGHTS=${WEIGHTS:-$ROOT/.config/ci-test-weights.txt}
[ -f "$ROOT/Cargo.toml" ] || { echo "no Cargo.toml in $ROOT" >&2; exit 1; }
TMP=$(mktemp -d "${TMPDIR:-/tmp}/test-pyramid.XXXXXX")
trap '[ -n "${KEEP:-}" ] || rm -rf "$TMP"' EXIT INT TERM

# toml_get <file> <section> <key>: the value of <key> in [<section>],
# quotes removed.
toml_get() {
  awk -v s="[$2]" -v k="$3" '
    /^[ \t]*\[/ { cur = $0; sub(/[ \t]*(#.*)?$/, "", cur); sub(/^[ \t]*/, "", cur); insec = (cur == s); next }
    insec {
      line = $0; sub(/^[ \t]*/, "", line)
      if (index(line, k) != 1) next
      rest = substr(line, length(k) + 1)
      if (rest !~ /^[ \t]*=/) next
      sub(/^[ \t]*=[ \t]*/, "", rest); sub(/[ \t]*#.*$/, "", rest); gsub(/"/, "", rest)
      print rest; exit
    }' "$1"
}

# main_bin_name <file>: the [[bin]] whose path is src/main.rs, if named.
main_bin_name() {
  awk '
    /^[ \t]*\[\[bin\]\]/ { inbin = 1; name = ""; path = ""; next }
    /^[ \t]*\[/ { if (inbin && path == "src/main.rs" && name != "") { print name; done = 1; exit } inbin = 0; next }
    inbin && /^[ \t]*name[ \t]*=/ { v = $0; sub(/^[^=]*=[ \t]*/, "", v); gsub(/"/, "", v); sub(/[ \t]*#.*$/, "", v); name = v }
    inbin && /^[ \t]*path[ \t]*=/ { v = $0; sub(/^[^=]*=[ \t]*/, "", v); gsub(/"/, "", v); sub(/[ \t]*#.*$/, "", v); path = v }
    END { if (!done && inbin && path == "src/main.rs" && name != "") print name }' "$1"
}

# test_targets <file>: <name> TAB <path> for each `[[test]]` that names a
# path.
test_targets() {
  awk '
    function flush() { if (intest && name != "" && path != "") print name "\t" path; intest = 0 }
    /^[ \t]*\[\[test\]\]/ { flush(); intest = 1; name = ""; path = ""; next }
    /^[ \t]*\[/ { flush(); next }
    intest && /^[ \t]*name[ \t]*=/ { v = $0; sub(/^[^=]*=[ \t]*/, "", v); sub(/[ \t]*#.*$/, "", v); gsub(/"/, "", v); name = v }
    intest && /^[ \t]*path[ \t]*=/ { v = $0; sub(/^[^=]*=[ \t]*/, "", v); sub(/[ \t]*#.*$/, "", v); gsub(/"/, "", v); path = v }
    END { flush() }' "$1"
}

# The packages: the workspace members, or the root package.
{
  if grep -q '^\[workspace\]' "$ROOT/Cargo.toml"; then
    awk '
      /^\[workspace\]/ { w = 1; next }
      /^\[/ { w = 0 }
      w && /^members[ \t]*=/ { m = 1 }
      m {
        line = $0; sub(/#.*/, "", line)
        while (match(line, /"[^"]*"/)) { print substr(line, RSTART + 1, RLENGTH - 2); line = substr(line, RSTART + RLENGTH) }
        if (line ~ /\]/) m = 0
      }' "$ROOT/Cargo.toml"
  fi
  if grep -q '^\[package\]' "$ROOT/Cargo.toml"; then echo .; fi
} > "$TMP/members.listed"
# A member may be a glob (`crates/*`): each directory it names that holds a
# Cargo.toml.
: > "$TMP/members"
while IFS= read -r member; do
  case "$member" in
    *[*?[]*)
      for d in "$ROOT"/$member; do
        if [ -f "$d/Cargo.toml" ]; then echo "${d#"$ROOT"/}" >> "$TMP/members"; fi
      done ;;
    *) echo "$member" >> "$TMP/members" ;;
  esac
done < "$TMP/members.listed"

# The targets: <package> <target> <kind> <root file>, tab separated, the
# root file relative to $ROOT.
TAB=$(printf '\t')
: > "$TMP/roots"
while IFS= read -r member; do
  dir=$member
  manifest="$ROOT/$dir/Cargo.toml"
  [ -f "$manifest" ] || { echo "no $dir/Cargo.toml" >&2; exit 1; }
  pkg=$(toml_get "$manifest" package name)
  [ -n "$pkg" ] || { echo "no package name in $dir/Cargo.toml" >&2; exit 1; }
  rel() { if [ "$dir" = . ]; then echo "$1"; else echo "$dir/$1"; fi; }

  libpath=$(toml_get "$manifest" lib path); libpath=${libpath:-src/lib.rs}
  if [ -f "$ROOT/$(rel "$libpath")" ]; then
    libname=$(toml_get "$manifest" lib name)
    libname=${libname:-$(echo "$pkg" | tr '-' '_')}
    if [ "$(toml_get "$manifest" lib test)" != false ]; then
      printf '%s\t%s\tlib\t%s\n' "$pkg" "$libname" "$(rel "$libpath")" >> "$TMP/roots"
    fi
    types=$(toml_get "$manifest" lib crate-type)
    doctestable=yes
    if [ -n "$types" ]; then
      case "$types" in *rlib*|*proc-macro*|*\[lib*|*" lib"*|*,lib*) ;; *) doctestable=no ;; esac
    fi
    [ "$(toml_get "$manifest" lib proc-macro)" = true ] && doctestable=yes
    if [ "$(toml_get "$manifest" lib doctest)" != false ] && [ "$doctestable" = yes ]; then
      printf '%s\t%s\tdoc\t%s\n' "$pkg" "$libname" "$(rel "$libpath")" >> "$TMP/roots"
    fi
  fi
  if [ -f "$ROOT/$(rel src/main.rs)" ]; then
    bin=$(main_bin_name "$manifest"); bin=${bin:-$pkg}
    printf '%s\t%s\tbin\t%s\n' "$pkg" "$bin" "$(rel src/main.rs)" >> "$TMP/roots"
  fi
  for f in "$ROOT/$(rel src/bin)"/*.rs "$ROOT/$(rel src/bin)"/*/main.rs; do
    [ -f "$f" ] || continue
    case "$f" in */main.rs) t=$(basename "$(dirname "$f")") ;; *) t=$(basename "$f" .rs) ;; esac
    printf '%s\t%s\tbin\t%s\n' "$pkg" "$t" "${f#"$ROOT"/}" >> "$TMP/roots"
  done
  for f in "$ROOT/$(rel tests)"/*.rs "$ROOT/$(rel tests)"/*/main.rs; do
    [ -f "$f" ] || continue
    case "$f" in */main.rs) t=$(basename "$(dirname "$f")") ;; *) t=$(basename "$f" .rs) ;; esac
    printf '%s\t%s\tintegration\t%s\n' "$pkg" "$t" "${f#"$ROOT"/}" >> "$TMP/roots"
  done
  # a `[[test]]` at a path of its own
  test_targets "$manifest" | while IFS="$TAB" read -r t p; do
    f=$(rel "$p")
    if [ -f "$ROOT/$f" ] && ! grep -q "$TAB$f\$" "$TMP/roots"; then
      printf '%s\t%s\tintegration\t%s\n' "$pkg" "$t" "$f" >> "$TMP/roots"
    fi
  done
done < "$TMP/members"
[ -s "$TMP/roots" ] || { echo "no test targets under $ROOT" >&2; exit 1; }

# The weights: <package>::<target> <seconds>.
if [ -f "$WEIGHTS" ]; then
  awk '$1 ~ /^[A-Za-z0-9_-]+::[A-Za-z0-9_-]+$/ && $2 ~ /^[0-9.]+$/ { print $1, $2 }' "$WEIGHTS" > "$TMP/weights"
else
  : > "$TMP/weights"
fi

: > "$TMP/rows"
awk -v root="$ROOT" -v weights="$TMP/weights" -v out="$TMP/rows" '
function dirname(p) { if (p !~ /\//) return "."; sub(/\/[^\/]*$/, "", p); return p }
function stem(p) { sub(/^.*\//, "", p); sub(/\.rs$/, "", p); return p }
function exists(p,   x, r) { r = (getline x < p); close(p); return r >= 0 }

# scan(line): sets CODE (comments removed, strings kept) and BARE (strings
# emptied too, for counting braces), carrying string state across lines.
function scan(line,   i, n, c, nx, k, h, code, bare) {
  if (!in_str && !in_raw && line !~ /["\/\047]/) { CODE = line; BARE = line; return }
  n = length(line); code = ""; bare = ""
  for (i = 1; i <= n; i++) {
    c = substr(line, i, 1)
    if (in_raw) {
      code = code c
      if (c == "\"") {
        h = substr(line, i + 1, raw_hashes)
        if (h == raw_tail) { in_raw = 0; code = code h; bare = bare "\"" ; i += raw_hashes }
      }
      continue
    }
    if (in_str) {
      code = code c
      if (c == "\\") { code = code substr(line, i + 1, 1); i++; continue }
      if (c == "\"") { in_str = 0; bare = bare "\"" }
      continue
    }
    nx = substr(line, i + 1, 1)
    if (c == "/" && nx == "/") break
    if (c == "\"") { in_str = 1; code = code c; bare = bare c; continue }
    if (c == "r" && (nx == "\"" || nx == "#") && (i == 1 || substr(line, i - 1, 1) !~ /[A-Za-z0-9_]/)) {
      k = i + 1; h = ""
      while (substr(line, k, 1) == "#") { h = h "#"; k++ }
      if (substr(line, k, 1) == "\"") {
        in_raw = 1; raw_hashes = length(h); raw_tail = h
        code = code substr(line, i, k - i + 1); bare = bare "\""; i = k; continue
      }
    }
    if (c == "\047") {
      # a char literal: x, \x, \u{..}; a lifetime has no closing quote
      if (substr(line, i + 2, 1) == "\047") { code = code substr(line, i, 3); i += 2; continue }
      if (nx == "\\") { k = index(substr(line, i + 2), "\047"); if (k > 0) { code = code substr(line, i, k + 2); i += k + 1; continue } }
    }
    code = code c; bare = bare c
  }
  CODE = code; BARE = bare
}

function count(s, ch,   t) { t = s; return gsub(ch, "", t) }

function uses_of(text) {
  if (text ~ /\.request\(|request_with_cookies\(|\.login\(|create_and_login_(user|admin)\(|\.oneshot\(|RecoveryVisit::|\.visit\(|\.visit_with\(/) return "H"
  if (text ~ /shared_app\(|TestApp|TestContext|PerfSite|shared_site\(|ensure_database_migrated|ScratchDb|database_url\(|redis_url\(|var\("DATABASE_URL"|var\("REDIS_URL"|PgPool::connect\(|\.connect\(|redis::Client|PluginRuntime|item_service_with_ref_plugin\(|wasmtime|SmtpSink|S3Config|fake_s3::|CARGO_BIN_EXE_/) return "S"
  return ""
}
function touches_of(text,   t) {
  t = ""
  if (text ~ /fs::|tempfile|TempDir|tempdir|project_root\(|repo_root\(/) t = t "f"
  if (text ~ /Command::new/) t = t "p"
  if (text ~ /TcpListener|TcpStream/) t = t "n"
  return t
}
function calls_of(text,   s, out, name) {
  s = text; out = " "
  # a free call `name(` or `path::name(`; a method call `.name(` is skipped
  while (match(s, /[.]?[A-Za-z_][A-Za-z0-9_]*[ \t]*\(/)) {
    name = substr(s, RSTART, RLENGTH); sub(/[ \t]*\($/, "", name)
    if (name !~ /^[.]/) out = out name " "
    s = substr(s, RSTART + RLENGTH)
  }
  return out
}

function end_fn() {
  if (fn_name == "") return
  fn_count++
  # the helpers of a test target are found across its files, those of a
  # library only in the file of the caller, where a common name (`new`)
  # would otherwise match
  FN_FILE[fn_count] = (kind == "integration" ? "*" : CUR_REL)
  FN_NAME[fn_count] = FN_FILE[fn_count] SUBSEP fn_name
  FN_USES[fn_count] = uses_of(fn_text)
  FN_TOUCH[fn_count] = touches_of(fn_text)
  FN_CALLS[fn_count] = calls_of(fn_bare)
  FN_TEST[fn_count] = fn_test; FN_TC[fn_count] = fn_tc
  fn_name = ""; fn_text = ""; fn_bare = ""; fn_test = ""
}

# walk(file, module path, mod-rs?, test code?, level): read one source file, record
# its tests (or doc tests), then follow its `mod x;` declarations.
function walk(f, mp, modrs, tc, lvl,   cfgtest, n, i, line, dir, childdir, nchild, m, name, p, pathattr, ims_n, depth, opens, closes, pending, fence, info, ok, j, tok, nt, ip, rel, cname, cpath, cmodrs) {
  if ((f in SEEN)) return
  SEEN[f] = 1
  n = 0
  while ((getline line < f) > 0) LINES[lvl, ++n] = line
  close(f)
  dir = dirname(f)
  childdir = modrs ? dir : dir "/" stem(f)
  rel = substr(f, length(root) + 2); CUR_REL = rel
  in_str = 0; in_raw = 0; depth = 0; pending = 0; pathattr = ""; ims_n = 0; nchild = 0; fence = 0
  fn_name = ""
  for (i = 1; i <= n; i++) {
    line = LINES[lvl, i]
    if (kind == "doc" && !in_str && !in_raw && line ~ /^[ \t]*\/\/[\/!]/) {
      p = line; sub(/^[ \t]*\/\/[\/!][ ]?/, "", p)
      if (p ~ /^[ \t]*```/) {
        if (fence) { fence = 0 }
        else {
          fence = 1
          info = p; sub(/^[ \t]*```+[ \t]*/, "", info); sub(/[ \t]*$/, "", info)
          ok = 1; nt = split(info, TOK, /[ ,\t]+/)
          for (j = 1; j <= nt; j++) {
            tok = TOK[j]
            if (tok == "" || tok == "rust" || tok == "ignore" || tok == "no_run" || tok == "should_panic" || tok == "compile_fail" || tok == "test_harness" || tok ~ /^edition/) continue
            ok = 0
          }
          if (ok) emit(rel ":" i, "", "", rel ":" i)
        }
      }
      continue
    }
    scan(line)
    if (CODE ~ /#\[[ \t]*cfg\((all\()?test[,)]/) cfgtest = 1
    if (kind != "doc" && CODE ~ /#\[[ \t]*(tokio::)?test[ \t]*(\]|\()/) pending = 1
    if (CODE ~ /#\[[ \t]*path[ \t]*=/) { pathattr = CODE; sub(/^.*path[ \t]*=[ \t]*"/, "", pathattr); sub(/".*$/, "", pathattr) }
    if (fn_name == "" && " " BARE ~ /[^A-Za-z0-9_]mod[ \t]+[A-Za-z_][A-Za-z0-9_]*[ \t]*;/) {
      m = " " BARE; sub(/^.*[^A-Za-z0-9_]mod[ \t]+/, "", m); name = m; sub(/[ \t]*;.*$/, "", name)
      ip = ""
      for (j = 1; j <= ims_n; j++) ip = ip "/" IMS_NAME[lvl, j]
      if (pathattr != "") { p = dir ip "/" pathattr; cmodrs = (p ~ /\/mod\.rs$/) }
      else if (exists(childdir ip "/" name ".rs")) { p = childdir ip "/" name ".rs"; cmodrs = 0 }
      else { p = childdir ip "/" name "/mod.rs"; cmodrs = 1 }
      if (exists(p)) {
        nchild++; CHILD[lvl, nchild] = p; CHILD_MODRS[lvl, nchild] = cmodrs
        CHILD_TC[lvl, nchild] = cfgtest || (ims_n ? IMS_TEST[lvl, ims_n] : tc)
        cname = name; for (j = ims_n; j >= 1; j--) cname = IMS_NAME[lvl, j] "::" cname
        CHILD_MP[lvl, nchild] = (mp == "" ? cname : mp "::" cname)
      }
      pathattr = ""
    }
    opens = count(BARE, "{"); closes = count(BARE, "}")
    if (fn_name == "" && " " BARE ~ /[^A-Za-z0-9_]mod[ \t]+[A-Za-z_][A-Za-z0-9_]*[ \t]*\{/) {
      m = " " BARE; sub(/^.*[^A-Za-z0-9_]mod[ \t]+/, "", m); name = m; sub(/[ \t]*\{.*$/, "", name)
      IMS_TEST[lvl, ims_n + 1] = cfgtest || (ims_n ? IMS_TEST[lvl, ims_n] : tc)
      ims_n++; IMS_NAME[lvl, ims_n] = name; IMS_DEPTH[lvl, ims_n] = depth
      pathattr = ""
    }
    # a doc root needs no call graph: only its fences are read
    if (kind != "doc" && fn_name == "" && " " BARE ~ /[^A-Za-z0-9_]fn[ \t]+[A-Za-z_][A-Za-z0-9_]*/) {
      m = " " BARE; sub(/^.*[^A-Za-z0-9_]fn[ \t]+/, "", m); match(m, /^[A-Za-z_][A-Za-z0-9_]*/); name = substr(m, 1, RLENGTH)
      fn_name = name; fn_depth = depth; fn_in = 0; fn_text = ""; fn_bare = ""; fn_test = ""
      fn_tc = cfgtest || (ims_n ? IMS_TEST[lvl, ims_n] : tc)
      if (pending && kind != "doc") {
        cname = name; for (j = ims_n; j >= 1; j--) cname = IMS_NAME[lvl, j] "::" cname
        fn_test = (mp == "" ? cname : mp "::" cname) SUBSEP rel ":" i
        pending = 0
      }
    }
    if (fn_name != "") { fn_text = fn_text " " CODE; fn_bare = fn_bare " " BARE }
    depth += opens - closes
    if (fn_name != "") {
      if (opens > 0) fn_in = 1
      if (fn_in && depth <= fn_depth) end_fn()
      else if (!fn_in && CODE ~ /;[ \t]*$/) { fn_name = ""; fn_text = ""; fn_bare = ""; fn_test = "" }
    }
    while (ims_n > 0 && depth <= IMS_DEPTH[lvl, ims_n]) ims_n--
    if (CODE ~ /[^ \t]/ && CODE !~ /^[ \t]*#/) cfgtest = 0
  }
  end_fn()
  for (j = 1; j <= nchild; j++) walk(CHILD[lvl, j], CHILD_MP[lvl, j], CHILD_MODRS[lvl, j], CHILD_TC[lvl, j], lvl + 1)
}

function emit(name, u, t, loc) {
  nrows++
  ROW_NAME[nrows] = name; ROW_USES[nrows] = u; ROW_TOUCH[nrows] = t; ROW_LOC[nrows] = loc
}

function has_letter(s, l) { return index(s, l) > 0 }
function merge(a, b,   k, c) { for (k = 1; k <= length(b); k++) { c = substr(b, k, 1); if (!index(a, c)) a = a c } return a }

function finish_target(   key, i, j, k, nc, changed, u, t, name, csvname, scope, w, uses, touch, parts) {
  # one name may be several fns: merge them
  split("", BYNAME_U); split("", BYNAME_T)
  for (i = 1; i <= fn_count; i++) {
    if (!FN_TC[i] && FN_TEST[i] == "") continue
    BYNAME_U[FN_NAME[i]] = merge(BYNAME_U[FN_NAME[i]], FN_USES[i])
    BYNAME_T[FN_NAME[i]] = merge(BYNAME_T[FN_NAME[i]], FN_TOUCH[i])
  }
  # the flags only grow, so this ends
  for (;;) {
    changed = 0
    for (i = 1; i <= fn_count; i++) {
      if (!(FN_NAME[i] in BYNAME_U)) continue
      nc = split(FN_CALLS[i], CALLS, " ")
      u = BYNAME_U[FN_NAME[i]]; t = BYNAME_T[FN_NAME[i]]
      for (k = 1; k <= nc; k++) { key = FN_FILE[i] SUBSEP CALLS[k]; if ((key in BYNAME_U) && key != FN_NAME[i]) { u = merge(u, BYNAME_U[key]); t = merge(t, BYNAME_T[key]) } }
      if (u != BYNAME_U[FN_NAME[i]] || t != BYNAME_T[FN_NAME[i]]) { changed = 1; BYNAME_U[FN_NAME[i]] = u; BYNAME_T[FN_NAME[i]] = t }
    }
    if (!changed) break
  }
  for (i = 1; i <= fn_count; i++) {
    if (FN_TEST[i] == "") continue
    split(FN_TEST[i], parts, SUBSEP)
    # the test itself, then what it calls (by the merged names)
    u = FN_USES[i]; t = FN_TOUCH[i]
    nc = split(FN_CALLS[i], CALLS, " ")
    for (k = 1; k <= nc; k++) { key = FN_FILE[i] SUBSEP CALLS[k]; if (key in BYNAME_U) { u = merge(u, BYNAME_U[key]); t = merge(t, BYNAME_T[key]) } }
    emit(parts[1], u, t, parts[2])
  }
  w = (kind == "integration" && ((pkg "::" tgt) in W)) ? W[pkg "::" tgt] : ""
  for (i = 1; i <= nrows; i++) {
    u = ROW_USES[i]
    if (kind == "doc") { uses = "none"; scope = "unit" }
    else if (has_letter(u, "H")) { uses = "http"; scope = "e2e" }
    else if (has_letter(u, "S")) { uses = "services"; scope = "integration" }
    else { uses = "none"; scope = (ROW_TOUCH[i] == "" ? "unit" : "integration") }
    touch = ""
    if (has_letter(ROW_TOUCH[i], "f")) touch = touch (touch == "" ? "" : " ") "fs"
    if (has_letter(ROW_TOUCH[i], "p")) touch = touch (touch == "" ? "" : " ") "process"
    if (has_letter(ROW_TOUCH[i], "n")) touch = touch (touch == "" ? "" : " ") "net"
    split(ROW_LOC[i], parts, SUBSEP)
    print pkg "," tgt "," kind "," csv(ROW_NAME[i]) "," uses "," scope "," touch "," (kind == "integration" ? (target_common ? "yes" : "no") : "") "," w "," csv(ROW_LOC[i]) > out
  }
}
function csv(s) { if (s ~ /[",]/) { gsub(/"/, "\"\"", s); return "\"" s "\"" } return s }

BEGIN {
  FS = "\t"
  while ((getline line < weights) > 0) { split(line, P, " "); W[P[1]] = P[2] }
  close(weights)
}
{
  pkg = $1; tgt = $2; kind = $3; file = root "/" $4
  split("", SEEN); fn_count = 0; nrows = 0
  target_common = 0
  if (kind == "integration") {
    while ((getline line < file) > 0) if (line ~ /^[ \t]*(pub[ \t]+)?mod[ \t]+common[ \t]*;/) target_common = 1
    close(file)
  }
  walk(file, "", 1, kind == "integration", 1)
  finish_target()
}
' "$TMP/roots"

{
  echo "package,target,kind,test,uses,scope,touches,common,weight_s,file"
  sort -t, -k1,1 -k3,3 -k2,2 -k4,4 "$TMP/rows"
} > "$OUT"

# The summary, from the rows.
awk -F, '
function pct(n, d) { return d ? sprintf("%5.1f", 100 * n / d) : "  0.0" }
NR == 1 { next }
{
  total++; kind[$3]++; scope[$6]++; ks[$3, $6]++
  if ($3 == "integration") {
    t = $1 "::" $2
    if (!(t in seen)) { seen[t] = 1; targets++; tw[t] = $9 }
    tn[t]++; ts[t, $6]++
  }
}
END {
  printf "Test pyramid census: %d tests\n\n", total
  printf "%-12s %7s %6s   %7s %7s %7s\n", "kind", "tests", "%", "unit", "integ", "e2e"
  split("lib bin doc integration", K, " ")
  for (i = 1; i <= 4; i++) {
    k = K[i]
    printf "%-12s %7d %6s   %7d %7d %7d\n", k, kind[k], pct(kind[k], total), ks[k, "unit"], ks[k, "integration"], ks[k, "e2e"]
  }
  printf "%-12s %7d %6s   %7d %7d %7d\n\n", "total", total, pct(total, total), scope["unit"], scope["integration"], scope["e2e"]
  printf "%-34s %7s %6s\n", "scope (what the test uses)", "tests", "%"
  printf "%-34s %7d %6s\n", "unit (none)", scope["unit"], pct(scope["unit"], total)
  printf "%-34s %7d %6s\n", "integration (services)", scope["integration"], pct(scope["integration"], total)
  printf "%-34s %7d %6s\n\n", "end to end (http)", scope["e2e"], pct(scope["e2e"], total)
  # integration targets by their heaviest test
  for (t in seen) {
    c = ts[t, "e2e"] ? "e2e" : (ts[t, "integration"] ? "integration" : "unit")
    if (ts[t, "unit"] && c != "unit") c = c " and unit"
    tc[c]++; tt[c] += tn[t]; tu[c] += ts[t, "unit"]
    if (tw[t] != "") { tws[c] += tw[t]; twn[c]++ } else unw[c]++
  }
  printf "%-28s %8s %7s %11s %12s %9s\n", "integration targets", "targets", "tests", "unit tests", "weight s", "unlisted"
  split("unit|integration|integration and unit|e2e|e2e and unit", C, "|")
  for (i = 1; i <= 5; i++) {
    c = C[i]
    printf "%-28s %8d %7d %11d %12.1f %9d\n", (c == "unit" ? "only unit tests" : (c ~ / and unit/ ? c " tests" : "no unit, " c)), tc[c], tt[c], tu[c], tws[c], unw[c]
    all_t += tc[c]; all_n += tt[c]; all_u += tu[c]; all_w += tws[c]; all_x += unw[c]
  }
  printf "%-28s %8d %7d %11d %12.1f %9d\n", "all", all_t, all_n, all_u, all_w, all_x
}' "$OUT"
