#!/usr/bin/env bash
# Test build-network-image.sh against stand ins for tofu, aws and docker: an
# empty catalogue copies the kernel image, an entry is built and layered on it,
# and an image already pushed is not made again. No AWS, no registry. Run by
# scripts/ci-infra-check.sh.
#
#   deploy/aws/scripts/test-build-network-image.sh
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
FAILS=0
ok() { echo "ok   $1"; }
bad() { echo "FAIL $1"; FAILS=$((FAILS + 1)); sed 's/^/     /' "$WORK/log"; }

mkdir -p "$WORK/bin"
export STATE="$WORK" TMPDIR="$WORK"
KERNEL="ghcr.io/example/trovato@sha256:$(printf 'a%.0s' $(seq 64))"
PUSHED="sha256:$(printf 'b%.0s' $(seq 64))"
export PUSHED

cat >"$WORK/bin/tofu" <<'SH'
#!/usr/bin/env bash
echo "tofu is not called: INSTALL_JSON is set" >&2; exit 1
SH
# The repository holds the image once docker has pushed one.
cat >"$WORK/bin/aws" <<'SH'
#!/usr/bin/env bash
case "$1 $2" in
"ecr describe-images") [[ -e "$STATE/pushed" ]] && echo "$PUSHED" ;;
"ecr get-login-password") echo token ;;
*) echo "fake aws: unexpected $*" >&2; exit 1 ;;
esac
SH
cat >"$WORK/bin/docker" <<'SH'
#!/usr/bin/env bash
echo "docker $*" >>"$STATE/docker.log"
case "$*" in
"buildx imagetools create "*) touch "$STATE/pushed" ;;
"buildx build "*) cp -R "${!#}" "$STATE/context"; touch "$STATE/pushed" ;;
esac
SH
# The catalogue build's compiler: writes the module it was asked for.
cat >"$WORK/bin/cargo" <<'SH'
#!/usr/bin/env bash
while [[ $# -gt 0 ]]; do [[ "$1" != --target-dir ]] || dir="$2"; shift; done
mkdir -p "$dir/wasm32-wasip1/release"
printf '\0asm' >"$dir/wasm32-wasip1/release/mysite.wasm"
SH
chmod +x "$WORK"/bin/*
export PATH="$WORK/bin:$PATH"
INSTALL_JSON="$(cat "$HERE/testdata/install-output.json")"
export INSTALL_JSON

run() { CATALOGUE="$1" bash "$HERE/build-network-image.sh" network "$KERNEL" >"$WORK/out" 2>"$WORK/log"; }
fresh() { rm -rf "$WORK/pushed" "$WORK/context" "$WORK/docker.log"; : >"$WORK/docker.log"; }

# 1. The catalogue as it is committed lists no plugin: a copy, no build.
fresh
if run "$HERE/../../hosted/catalogue.toml" && [[ "$(cat "$WORK/out")" == *"/network@$PUSHED" ]] &&
    grep -qE "^docker buildx imagetools create --tag [^ ]+/network:kernel-aaaaaaaaaaaa-catalogue-[0-9a-f]{12} $KERNEL\$" "$WORK/docker.log" &&
    ! grep -q 'buildx build' "$WORK/docker.log"; then
    ok "an empty catalogue copies the kernel image, by digest"
else bad "an empty catalogue copies the kernel image"; fi

# 2. The same pair again: nothing is made.
: >"$WORK/docker.log"
if run "$HERE/../../hosted/catalogue.toml" && [[ "$(cat "$WORK/out")" == *"/network@$PUSHED" ]] && [[ ! -s "$WORK/docker.log" ]]; then
    ok "an image already there is printed, not made again"
else bad "an image already there"; fi

# 3. An entry is built and layered on the kernel image.
fresh
repo="$WORK/repo"
mkdir -p "$repo"
printf 'name = "mysite"\napi_version = "0.1"\ndefault_enabled = false\n' >"$repo/mysite.info.toml"
git -C "$repo" init -q
git -C "$repo" add .
git -C "$repo" -c user.name=t -c user.email=t@example.invalid commit -qm plugin
printf '[[plugin]]\nname = "mysite"\ngit = "%s"\nrev = "%s"\npackage = "mysite"\n' "$repo" "$(git -C "$repo" rev-parse HEAD)" >"$WORK/catalogue.toml"
if run "$WORK/catalogue.toml" && [[ -f "$WORK/context/plugins-extra/mysite/mysite.wasm" ]] &&
    grep -qx "FROM $KERNEL" "$WORK/context/Dockerfile" && grep -qx 'ENV PLUGINS_DIR=/app/plugins:/app/plugins-extra' "$WORK/context/Dockerfile" &&
    grep -q 'platform linux/amd64,linux/arm64' "$WORK/docker.log" && ! grep -q 'imagetools create' "$WORK/docker.log"; then
    ok "a catalogue entry is built and layered on the kernel image"
else bad "a catalogue entry is layered"; fi

echo
if [[ "$FAILS" -ne 0 ]]; then echo "$FAILS check(s) failed"; exit 1; fi
echo "build-network-image.sh: all checks passed"
