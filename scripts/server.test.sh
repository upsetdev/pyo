#!/usr/bin/env bash
# deploy/server.sh, the bootstrap, without a machine to set up: its
# functions are sourced (all but the last line, which runs it), and curl,
# cosign, sudo and pyo-server are stubbed. Run: bash scripts/server.test.sh
set -euo pipefail
cd "$(dirname "$0")/.."
export LC_ALL=C

bash -n deploy/server.sh

failed=0
check() { # $1: what, $2: output, $3: grep -E pattern, $4: "has" or "lacks"
  if grep -qE -- "$3" <<<"$2"; then
    [ "$4" = has ] && return 0
  else
    [ "$4" = lacks ] && return 0
  fi
  printf 'FAIL: %s (%s %s)\n%s\n' "$1" "$4" "$3" "$2" >&2
  failed=1
}

# What it sets outside its functions goes along when it runs again with
# sudo (its SETTINGS). Without it, a sudo user's run fails at once.
missing=$(bash -c '
  vars() { compgen -v | sort; }
  a=$(vars)
  source <(sed "\$d" deploy/server.sh)
  comm -13 <(echo "$a") <(vars) | grep -vxE "a|PIPESTATUS|SETTINGS|${SETTINGS// /|}" || true
')
check "every setting outside the functions is in SETTINGS" "$missing" "." lacks

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# ── A download of the script that stops ──
# Cut after any line but the last, the script runs nothing: no command
# that looks at or changes the machine is called.
stubs=$tmp/stubs
mkdir -p "$stubs"
for c in curl sudo install id uname mktemp cosign; do
  printf '#!/bin/sh\necho %s >>"%s/ran"\n' "$c" "$tmp" >"$stubs/$c"
  chmod +x "$stubs/$c"
done
lines=$(wc -l <deploy/server.sh)
for n in $(seq 1 $((lines - 1))); do
  head -n "$n" deploy/server.sh | PATH="$stubs:$PATH" bash -s -- sandbox pyos1_cut >/dev/null 2>&1 || true
done
check "a script cut off runs nothing" "$(cat "$tmp/ran" 2>/dev/null || true)" "." lacks

# shellcheck source=/dev/null
source <(sed '$d' deploy/server.sh)
set +e
eval "orig_$(declare -f defaults)"
eval "defaults() { orig_defaults; DEST=$tmp/dest; }"
sleep() { :; }
commit=$(printf 'a%.0s' {1..40})
token=pyos1_eyJ2IjoxfQ.0123abcd

# ── Options ──
out=$( (defaults; parse_args sandbox "$token" --edge-domain sbx.example.com --version 0.53.0 &&
  echo "pass=${PASS[*]} rest=${REST[*]} token=$PYO_SERVER_TOKEN version=$VERSION") 2>&1)
check "the token leaves the arguments" "$out" "^pass=sandbox --edge-domain sbx.example.com --version 0.53.0 rest=sandbox --edge-domain sbx.example.com --version 0.53.0 token=$token version=0.53.0$" has
out=$( (defaults; parse_args token show "$token" --version 0.53.0 && echo "pass=${PASS[*]} token=${PYO_SERVER_TOKEN:-}") 2>&1)
check "but not token show's" "$out" "^pass=token show $token --version 0.53.0 token=$" has
out=$( (defaults; parse_args sandbox - --version 0.53.0 && echo "pass=${PASS[*]}") 2>&1)
check "- (paste it) goes on" "$out" "^pass=sandbox - --version 0.53.0$" has
out=$( (defaults; parse_args sandbox "$token" pyoj1_x.1 --version 0.53.0) 2>&1)
check "two tokens are refused" "$out" "more than one token" has
out=$( (defaults; parse_args sandbox --version 0.53.0 --dev-commit "$commit") 2>&1)
check "--version and --dev-commit don't go together" "$out" "not both" has
out=$( (defaults; parse_args sandbox --dev-commit abc123) 2>&1)
check "--dev-commit takes a full hash" "$out" "40 hex digits" has
out=$( (defaults; parse_args sandbox --version 'x;y') 2>&1)
check "--version is a release version" "$out" "isn't a release version" has
out=$( (defaults; parse_args sandbox --version v0.53.0-rc.1 && echo "version=$VERSION") 2>&1)
check "a release candidate's version is one" "$out" "^version=0.53.0-rc.1$" has
out=$( (defaults; parse_args sandbox "$token") 2>&1)
check "a copy without a release needs --version" "$out" "Give the Pyo release with --version" has
out=$( (stamped_release() { echo 0.53.0; }; defaults; parse_args sandbox "$token" && echo "version=$VERSION") 2>&1)
check "a stamped copy knows its release" "$out" "^version=0.53.0$" has
echo bin >"$tmp/built"
out=$( (defaults; parse_args sandbox "$token" --bin "$tmp/built") 2>&1)
check "--bin needs --dev" "$out" "Add --dev" has
out=$( (defaults; parse_args sandbox --bin "$tmp/nothing" --dev) 2>&1)
check "--bin needs a file" "$out" "isn't a file" has
out=$( (defaults; parse_args sandbox "$token" --bin "$tmp/built" --dev && echo "pass=${PASS[*]} rest=${REST[*]} bin=$BIN_FILE") 2>&1)
check "--bin doesn't go on, --dev does" "$out" "^pass=sandbox --dev rest=sandbox --bin $tmp/built --dev bin=$tmp/built$" has
out=$( (defaults; parse_args sandbox --dev --bin) 2>&1)
check "--bin without a file says so" "$out" "isn't a file" has

# ── Fake releases ──
# fake_server FILE VERSION [COMMIT]: a pyo-server that says VERSION (and a
# development build's commit), and otherwise prints what it got.
fake_server() {
  {
    echo '#!/bin/sh'
    echo 'if [ "$1" = version ]; then'
    echo "  echo $2"
    [ -z "${3:-}" ] || echo "  echo commit $3"
    echo '  exit 0'
    echo 'fi'
    echo 'echo "pyo-server args: $*"'
    echo 'echo "pyo-server token: ${PYO_SERVER_TOKEN:-none}"'
  } >"$1"
  chmod +x "$1"
}
fake_server "$tmp/server-0.53.0" 0.53.0
fake_server "$tmp/server-0.54.0" 0.54.0
fake_server "$tmp/server-dev" 0.52.1 "$commit"
sum_of() { sha256sum "$1" | cut -d' ' -f1; }
s53=$(sum_of "$tmp/server-0.53.0") s54=$(sum_of "$tmp/server-0.54.0") sdev=$(sum_of "$tmp/server-dev")
other=$(printf '9%.0s' {1..64})
# release.json as release-manifest.ts writes it: pretty-printed.
release_json_of() { # $1: x86_64 sum, or nothing for none
  printf '{\n  "version": "0.53.0",\n'
  [ -z "$1" ] || printf '  "server": {\n    "linux-x86_64": "%s",\n    "linux-aarch64": "%s"\n  },\n' "$1" "$other"
  printf '  "scripts": {\n    "server.sh": "%s"\n  }\n}\n' "$other"
}
# curl: records each URL, and serves what the URL names.
curl() {
  local a o="" url=""
  for a in "$@"; do case "$a" in http*) url=$a ;; esac; done
  echo "$url" >>"$tmp/urls"
  case "$url" in
    https://ghcr.io/token*) echo '{"token":"anon"}'; return 0 ;;
  esac
  for a in "$@"; do
    if [ "$o" = 1 ]; then
      case "$url" in
        */v0.53.0/release.json) release_json_of "${rel_sum-$s53}" >"$a" ;;
        */v0.54.0/release.json) release_json_of "$s54" | sed 's/0.53.0/0.54.0/' >"$a" ;;
        *.sigstore.json) echo '{}' >"$a" ;;
        */v0.53.0/pyo-server-linux-x86_64)
          [ -z "${cut_short:-}" ] || { echo partial >"$a"; echo "curl: (18) transfer closed" >&2; return 18; }
          [ -z "${too_big:-}" ] || { head -c 4096 /dev/zero >"$a"; return 0; }
          cp "${serve:-$tmp/server-0.53.0}" "$a" ;;
        */v0.54.0/pyo-server-linux-x86_64) cp "$tmp/server-0.54.0" "$a" ;;
        */manifests/*)
          printf '{"schemaVersion":2,"layers":[{"mediaType":"application/vnd.oci.image.layer.v1.tar","digest":"sha256:%s","size":10,"annotations":{"org.opencontainers.image.title":"release.json"}},\n {"mediaType":"application/vnd.oci.image.layer.v1.tar","digest":"sha256:%s","size":2,"annotations":{"org.opencontainers.image.title":"release.json.sigstore.json"}}]}' "$rj" "$rs" >"$a" ;;
        */blobs/sha256:"$rj") release_json_of "$sdev" | sed "s/^  \"version\": .*/  \"commit\": \"$dev_for\",\n  \"version\": \"0.52.1\",/" >"$a" ;;
        */blobs/sha256:"$rs") echo '{}' >"$a" ;;
        */blobs/sha256:"$sdev") cp "$tmp/server-dev" "$a" ;;
        *) return 22 ;;
      esac
      o=""
    fi
    [ "$a" = -o ] && o=1
  done
  return 0
}
cosign() { echo "$*" >"$tmp/cosign-args"; [ -z "${cosign_fails:-}" ] || { echo "none of the expected identities matched" >&2; return 1; }; }
rj=$(printf '1%.0s' {1..64}) rs=$(printf '2%.0s' {1..64})
# fetch_with ARGS...: the options, then fetch, then what's in $WORK.
fetch_with() {
  defaults
  parse_args "$@" || return 1
  ARCH=x86_64 WORK=$(mktemp -d -p "$tmp")
  fetch && echo "fetched $(sum_of "$WORK/pyo-server")"
}
reset() { rm -f "$tmp/urls" "$tmp/cosign-args"; }

# ── The pin: the release's own copy ──
reset
out=$( (stamped_release() { echo 0.53.0; }; PYO_SERVER_SHA256_X86_64=$s53; fetch_with sandbox "$token") 2>&1)
check "a stamped copy checks its pin" "$out" "^fetched $s53$" has
check "and shows the download" "$out" "^✓ Downloaded pyo-server 0.53.0$" has
check "from the release" "$(cat "$tmp/urls")" "^https://github.com/upsetdev/pyo/releases/download/v0.53.0/pyo-server-linux-x86_64$" has
check "with no release.json" "$(cat "$tmp/urls")" "release.json" lacks
check "and no cosign" "$(cat "$tmp/cosign-args" 2>/dev/null)" "." lacks
reset
out=$( (stamped_release() { echo 0.53.0; }; PYO_SERVER_SHA256_X86_64=$s53; PYO_RELEASES=https://mirror.example/pyo; fetch_with sandbox "$token") 2>&1)
check "PYO_RELEASES names a mirror" "$(cat "$tmp/urls")" "^https://mirror.example/pyo/v0.53.0/pyo-server-linux-x86_64$" has

# ── A wrong checksum ──
reset
out=$( (stamped_release() { echo 0.53.0; }; PYO_SERVER_SHA256_X86_64=$other; fetch_with sandbox "$token") 2>&1)
check "a download that doesn't match its pin is refused" "$out" "doesn't match its checksum. Nothing was changed" has
check "and goes no further" "$out" "^fetched" lacks
check "and shows no sha256sum output" "$out" "FAILED|WARNING" lacks
reset
out=$( (stamped_release() { echo 0.53.0; }; PYO_SERVER_SHA256_X86_64=$s54; serve=$tmp/server-0.54.0; fetch_with sandbox "$token") 2>&1)
check "a binary of another release is refused" "$out" "isn't Pyo 0.53.0. Nothing was changed" has

# ── cosign: a copy without pins ──
reset
out=$( (fetch_with sandbox "$token" --version 0.53.0) 2>&1)
check "a copy without pins checks release.json" "$out" "^fetched $s53$" has
check "its signature first" "$out" "^→ Checking the release's signature…$" has
check "for exactly the release's tag" "$(cat "$tmp/cosign-args")" "verify-blob --bundle .*release.json.sigstore.json --certificate-identity https://github.com/upsetdev/pyo/.github/workflows/release.yml@refs/tags/v0.53.0 --certificate-oidc-issuer https://token.actions.githubusercontent.com .*release.json$" has
check "never any v* tag" "$(cat "$tmp/cosign-args")" "identity-regexp" lacks
reset
out=$( (stamped_release() { echo 0.53.0; }; PYO_SERVER_SHA256_X86_64=$s53; fetch_with sandbox "$token" --version 0.54.0) 2>&1)
check "another release than the stamped one uses cosign" "$out" "^fetched $s54$" has
check "with that release's identity" "$(cat "$tmp/cosign-args")" "refs/tags/v0.54.0 " has
reset
out=$( (cosign_fails=1 fetch_with sandbox --version 0.53.0) 2>&1)
check "a bad signature stops it" "$out" "signature doesn't check out" has
check "before the binary is downloaded" "$(cat "$tmp/urls")" "pyo-server-linux" lacks
reset
out=$( (rel_sum="" fetch_with sandbox --version 0.53.0) 2>&1)
check "a release without pyo-server's sum is refused" "$out" "doesn't list pyo-server's checksum" has
reset
out=$( (fetch_with sandbox --version 0.53.0; [ -x "$WORK/cosign" ] && echo "own cosign") 2>&1)
check "cosign on the machine is used, not downloaded" "$out" "own cosign" lacks

# ── A development build ──
reset
out=$( (dev_for=$commit fetch_with sandbox "$token" --dev-commit "$commit") 2>&1)
check "a development build's pyo-server is used" "$out" "^fetched $sdev$" has
check "from its commit's artifact on ghcr.io" "$(cat "$tmp/urls")" "^https://ghcr.io/v2/upsetdev/pyo-dev/release/manifests/$commit$" has
check "by the sum it lists" "$(cat "$tmp/urls")" "^https://ghcr.io/v2/upsetdev/pyo-dev/release/blobs/sha256:$sdev$" has
check "never from a release" "$(cat "$tmp/urls")" "releases/download" lacks
check "signed by the dev workflow on dev, exactly" "$(cat "$tmp/cosign-args")" "verify-blob --bundle .*release.json.sigstore.json --certificate-identity https://github.com/upsetdev/pyo/.github/workflows/dev-images.yml@refs/heads/dev --certificate-oidc-issuer https://token.actions.githubusercontent.com .*release.json$" has
reset
out=$( (dev_for=$(printf 'b%.0s' {1..40}) fetch_with sandbox --dev-commit "$commit") 2>&1)
check "another commit's files are refused" "$out" "for another commit than aaaaaaaaaaaa" has
check "before the binary is downloaded" "$(cat "$tmp/urls")" "blobs/sha256:$sdev" lacks

# ── A binary download that stops ──
reset
out=$( (stamped_release() { echo 0.53.0; }; PYO_SERVER_SHA256_X86_64=$s53; cut_short=1 fetch_with sandbox) 2>&1)
check "a download that stops says to run it again" "$out" "Couldn't download pyo-server for Pyo 0.53.0.*run the same command again\.$" has
check "after four tries" "$(grep -c 'pyo-server-linux' "$tmp/urls")" "^4$" has
check "and shows its step failed" "$out" "^✗ Downloading pyo-server 0.53.0$" has
reset
out=$( (stamped_release() { echo 0.53.0; }; PYO_SERVER_SHA256_X86_64=$s53; SERVER_MAX=1024 too_big=1 fetch_with sandbox) 2>&1)
check "a download larger than a pyo-server is refused" "$out" "Couldn't download pyo-server" has
check "with curl told the limit" "$(declare -f download)" "--max-filesize \"\\\$SERVER_MAX\"" has

# ── The whole run ──
# run_main ARGS...: main as root, its pyo-server in $tmp/dest.
id() { [ "$1" = -u ] && echo 0 || command id "$@"; }
check_system() { ARCH=x86_64; }
run_main() { (main "$@") 2>&1; }
rm -rf "$tmp/dest"
reset
out=$(stamped_release() { echo 0.53.0; }; PYO_SERVER_SHA256_X86_64=$s53; run_main sandbox "$token" --edge-domain sbx.example.com)
check "it installs pyo-server and runs it" "$out" "^pyo-server args: sandbox --edge-domain sbx.example.com$" has
check "with the token in PYO_SERVER_TOKEN" "$out" "^pyo-server token: $token$" has
check "in /usr/local/bin, by rename" "$(ls -A "$tmp/dest")" "^pyo-server$" has
check "leaving no .new file" "$(ls -A "$tmp/dest")" "\.new" lacks
reset
out=$(stamped_release() { echo 0.53.0; }; PYO_SERVER_SHA256_X86_64=$other; run_main sandbox "$token")
check "pyo-server at that release already isn't downloaded" "$(cat "$tmp/urls" 2>/dev/null)" "." lacks
check "and runs" "$out" "^pyo-server args: sandbox$" has
reset
cp "$tmp/server-0.53.0" "$tmp/dest/pyo-server"
out=$(stamped_release() { echo 0.53.0; }; PYO_SERVER_SHA256_X86_64=$other; run_main sandbox "$token" --version 0.54.0)
check "another release is downloaded" "$out" "^✓ Downloaded pyo-server 0.54.0$" has
check "and runs" "$out" "^pyo-server args: sandbox --version 0.54.0$" has
reset
cp "$tmp/server-0.53.0" "$tmp/dest/pyo-server"
out=$(stamped_release() { echo 0.53.0; }; PYO_SERVER_SHA256_X86_64=$other; run_main sandbox --version 0.54.0 --dev-commit x)
check "a bad option changes nothing" "$(sum_of "$tmp/dest/pyo-server")" "^$s53$" has
out=$(stamped_release() { echo 0.53.0; }; PYO_SERVER_SHA256_X86_64=$other; run_main sandbox "$token" --version 0.53.1)
check "a failed download leaves the old pyo-server" "$(sum_of "$tmp/dest/pyo-server")" "^$s53$" has
check "and runs nothing" "$out" "pyo-server args" lacks
out=$(run_main sandbox "$token" --bin "$tmp/server-0.54.0" --dev)
check "--bin --dev installs the given file" "$(sum_of "$tmp/dest/pyo-server")" "^$s54$" has
check "and says it isn't checked" "$out" "isn't checked \\(--dev\\)" has
check "and runs it with --dev" "$out" "^pyo-server args: sandbox --dev$" has
unset -f id check_system

# ── sudo: the root shell gets the functions, SETTINGS and PYO_*, and the
# token on its standard input ──
bin=$tmp/fakebin
mkdir -p "$bin"
cat >"$bin/id" <<'SH'
#!/bin/sh
[ "$1" = -u ] && [ -n "${FAKE_ROOT:-}" ] && { echo 0; exit 0; }
exec /usr/bin/id "$@"
SH
cat >"$bin/sudo" <<SH
#!/bin/sh
echo "\$*" >"$tmp/sudo-args"
exec env FAKE_ROOT=1 "\$@"
SH
chmod +x "$bin/id" "$bin/sudo"
check_system() { ARCH=x86_64; echo "root: mirror=${PYO_RELEASES:-} pin=$PYO_SERVER_SHA256_X86_64 dest=$DEST"; }
cp "$tmp/server-0.53.0" "$tmp/dest/pyo-server"
out=$(PATH="$bin:$PATH" PYO_RELEASES=https://mirror.example bash -c "$(declare -f); $(declare -p SETTINGS $SETTINGS); main \"\$@\"" \
  server.sh sandbox "$token" --version 0.53.0 2>&1)
check "sudo is asked" "$out" "Pyo needs root. Asking sudo" has
check "the root shell has the options, SETTINGS and PYO_*" "$out" "^root: mirror=https://mirror.example pin= dest=$tmp/dest$" has
check "and runs pyo-server" "$out" "^pyo-server args: sandbox --version 0.53.0$" has
check "with the token" "$out" "^pyo-server token: $token$" has
check "which isn't in sudo's arguments" "$(cat "$tmp/sudo-args")" "pyos1_" lacks
out=$(PATH="$bin:$PATH" bash -c "$(declare -f); $(declare -p SETTINGS $SETTINGS); main \"\$@\"" server.sh status --version 0.53.0 2>&1)
check "without a token, pyo-server gets none" "$out" "^pyo-server token: none$" has

[ "$failed" = 0 ] && echo "server.sh: all checks passed"
exit "$failed"
