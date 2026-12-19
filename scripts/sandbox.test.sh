#!/usr/bin/env bash
# deploy/sandbox.sh's functions, without a machine to set up: its functions
# are sourced (all but the last line, which runs it), and the commands that
# would change the machine are stubbed. Run: bash scripts/sandbox.test.sh
set -euo pipefail
cd "$(dirname "$0")/.."
export LC_ALL=C

bash -n deploy/sandbox.sh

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
  source <(sed "\$d" deploy/sandbox.sh)
  comm -13 <(echo "$a") <(vars) | grep -vxE "a|PIPESTATUS|SETTINGS|${SETTINGS// /|}" || true
')
check "every setting outside the functions is in SETTINGS" "$missing" "." lacks

# shellcheck source=/dev/null
source <(sed '$d' deploy/sandbox.sh)
json_ok_early() { python3 -c 'import json,sys; json.load(open(sys.argv[1])); print("json")' "$1" 2>&1; }
set +e
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
code=$(printf '%064d' 7)
ckey=$(printf 'k%.0s' {1..43})
args=(--pyo-url https://pyo.tail1234.ts.net --command-key "$ckey" --server sbs_abc123 --name sbx-1 --code "$code" --tailscale-key tskey-auth-x --version 0.4.0)

# ── Options ──
defaults
ETC=$tmp/etc
out=$( (parse_args "${args[@]}" && echo "parsed $SERVER $NAME $VERSION") 2>&1)
check "the full command parses" "$out" "^parsed sbs_abc123 sbx-1 0.4.0$" has
out=$( (defaults; ETC=$tmp/etc; parse_args --pyo-url https://p.example --command-key "$ckey" --server sbs_a --name n --version 0.4.0) 2>&1)
check "a first join needs a code" "$out" "Copy the full command from Pyo" has
out=$( (defaults; ETC=$tmp/etc; parse_args --pyo-url https://p.example --command-key "$ckey" --server sbs_a --name n --code 'abc;rm' --version 0.4.0) 2>&1)
check "a code is hex only" "$out" "join code is wrong" has
out=$( (defaults; ETC=$tmp/etc; parse_args --pyo-url https://p.example --command-key "$ckey" --server sbs_a --name Bad_Name --code "$code" --version 0.4.0) 2>&1)
check "names are DNS labels" "$out" "isn't a server name" has
# A command from before 0.52.0: the server needs its Update command.
out=$( (defaults; ETC=$tmp/etc; parse_args --pyo pyo.tail1234.ts.net:5006 --server sbs_a --name n --code "$code" --version 0.4.0) 2>&1)
check "--pyo is refused with what to do" "$out" "needs an update. Press Update on it in Pyo, then run the command it shows here\.$" has
out=$( (defaults; ETC=$tmp/etc; parse_args --server sbs_a --code "$code") 2>&1)
check "a release or a bundle is needed" "$out" "--version" has
(defaults; parse_args --not-an-option) >/dev/null 2>&1
check "an unknown option exits 2" "$?" "^2$" has
out=$( (defaults; parse_args --uninstall && echo "uninstall=$UNINSTALL") 2>&1)
check "--uninstall needs nothing else" "$out" "^uninstall=1$" has
mkdir -p "$tmp/etc" && echo '{}' >"$tmp/etc/config.json"
out=$( (defaults; ETC=$tmp/etc; parse_args --version 0.4.1 && echo updating) 2>&1)
check "a joined server updates without a code" "$out" "^updating$" has
rm -f "$tmp/etc/config.json"

# ── Pyo's address and command key ──
cloud=(--pyo-url https://agent.pyo.example --server sbs_abc123 --name sbx-1 --code "$code" --tailscale-key tskey-auth-x --command-key "$ckey,$ckey" --version 0.51.1)
out=$( (defaults; ETC=$tmp/etc; parse_args "${cloud[@]}" && echo "parsed $PYO_URL $SERVER $NAME $COMMAND_KEY") 2>&1)
check "the hosted command parses" "$out" "^parsed https://agent.pyo.example sbs_abc123 sbx-1 $ckey,$ckey$" has
out=$( (defaults; ETC=$tmp/etc; parse_args "${cloud[@]}" --edge-domain sbx.example.com && echo "edge=$EDGE_DOMAIN") 2>&1)
check "and takes an edge domain" "$out" "^edge=sbx.example.com$" has
out=$( (defaults; ETC=$tmp/etc; parse_args "${cloud[@]}" --pyo x:1) 2>&1)
check "--pyo isn't taken with --pyo-url either" "$out" "needs an update" has
out=$( (defaults; ETC=$tmp/etc; parse_args --pyo-url https://agent.pyo.example --server sbs_a --name n --code "$code" --version 0.51.1) 2>&1)
check "--pyo-url needs the command key" "$out" "it has --pyo-url, --command-key" has
out=$( (defaults; ETC=$tmp/etc; parse_args "${cloud[@]}" --pyo-url http://agent.pyo.example) 2>&1)
check "Pyo's address is HTTPS" "$out" "isn't Pyo's HTTPS address" has
out=$( (defaults; ETC=$tmp/etc; parse_args "${cloud[@]}" --pyo-url http://127.0.0.1:8080 --dev && echo parsed) 2>&1)
check "or HTTP with --dev" "$out" "^parsed$" has
out=$( (defaults; ETC=$tmp/etc; parse_args "${cloud[@]}" --pyo-url http://100.101.102.103:8000 && echo parsed) 2>&1)
check "or HTTP to Pyo's tailnet IP (self-hosted)" "$out" "^parsed$" has
out=$( (defaults; ETC=$tmp/etc; parse_args "${cloud[@]}" --pyo-url http://100.200.1.2:8000) 2>&1)
check "but not to another 100.x address" "$out" "isn't Pyo's HTTPS address" has
out=$( (defaults; ETC=$tmp/etc; parse_args "${cloud[@]}" --pyo-url http://100.64.0.1:8000/x) 2>&1)
check "nor with a path" "$out" "isn't Pyo's HTTPS address" has
out=$( (defaults; ETC=$tmp/etc; parse_args "${cloud[@]}" --command-key 'abc;rm -rf') 2>&1)
check "the command key is base64url" "$out" "command key is wrong" has
out=$( (defaults; ETC=$tmp/etc; parse_args --pyo-url https://agent.pyo.example --server sbs_a --name n --code "$code" --version 0.4.0) 2>&1)
check "--pyo-url needs --command-key" "$out" "it has --pyo-url, --command-key" has
out=$( (defaults; ETC=$tmp/etc; parse_args "${cloud[@]}" --pyo-url https://agent.pyo.example/ && echo "url=$PYO_URL") 2>&1)
check "a trailing slash is dropped" "$out" "^url=https://agent.pyo.example$" has

# ── The release's files ──
defaults
ARCH=x86_64 VERSION=0.4.0
check "the release URL" "$(bundle_url)" "^https://github.com/upsetdev/pyo/releases/download/v0.4.0/pyo-sandbox-linux-x86_64.tar.gz$" has
mkdir -p "$tmp/b"
for f in pyo-sandbox pyo-envd firecracker jailer vmlinux; do echo "$f" >"$tmp/b/$f"; done
tar -czf "$tmp/bundle.tar.gz" -C "$tmp/b" .
sum=$(sha256sum "$tmp/bundle.tar.gz" | cut -d' ' -f1)
WORK=$tmp/work1 BUNDLE=$tmp/bundle.tar.gz BUNDLE_SHA256=$sum
mkdir -p "$WORK"
out=$( (fetch_bundle && ls "$WORK/bundle") 2>&1)
check "a local bundle with its checksum is used" "$out" "vmlinux" has
WORK=$tmp/work1b BUNDLE_SHA256=$(printf '%064d' 0)
mkdir -p "$WORK"
out=$( (fetch_bundle && echo "went on") 2>&1)
check "a local bundle that doesn't match is refused" "$out" "don't match their checksum" has
check "and goes no further" "$out" "went on" lacks
WORK=$tmp/work1c BUNDLE_SHA256="" DEV=1
mkdir -p "$WORK"
out=$( (fetch_bundle && ls "$WORK/bundle") 2>&1)
check "--dev uses a local bundle unchecked" "$out" "vmlinux" has
check "and says so" "$out" "aren't checked \\(--dev\\)" has
out=$( (defaults; ETC=$tmp/etc; parse_args --server sbs_a --name n --code "$code" --pyo-url https://p.example --command-key "$ckey" --bundle "$tmp/bundle.tar.gz") 2>&1)
check "--bundle alone is refused" "$out" "--bundle needs a checksum" has
out=$( (defaults; ETC=$tmp/etc; parse_args --server sbs_a --name n --code "$code" --pyo-url https://p.example --command-key "$ckey" --bundle "$tmp/bundle.tar.gz" --dev && echo parsed) 2>&1)
check "--bundle with --dev parses" "$out" "^parsed$" has
out=$( (defaults; ETC=$tmp/etc; parse_args --server sbs_a --name n --code "$code" --pyo-url https://p.example --command-key "$ckey" --bundle "$tmp/bundle.tar.gz" --bundle-sha256 nothex) 2>&1)
check "--bundle-sha256 is a sha256" "$out" "64 hex digits" has
rm "$tmp/b/jailer" && tar -czf "$tmp/short.tar.gz" -C "$tmp/b" .
WORK=$tmp/work2 BUNDLE=$tmp/short.tar.gz DEV=1
mkdir -p "$WORK"
out=$( (fetch_bundle) 2>&1)
check "a bundle without the jailer is refused" "$out" "have no jailer" has
# A download shows progress, and its failure says what to do, without
# curl's own words.
curl() { echo "curl: (6) Could not resolve host" >&2; return 6; }
WORK=$tmp/work2b BUNDLE="" DEV="" BUNDLE_SHA256=""
mkdir -p "$WORK"
out=$( (fetch_bundle) 2>&1)
check "the release's checksums come first" "$out" "^→ Downloading the release's checksums…$" has
check "a failed download says to run it again" "$out" "Couldn't download release.json of Pyo 0.4.0.*run the same command again\.$" has
WORK=$tmp/work2b2 BUNDLE_SHA256=$(printf '%064d' 0)
mkdir -p "$WORK"
out=$( (fetch_bundle) 2>&1)
check "the download shows progress" "$out" "^→ Downloading the sandbox files…$" has
check "and its failure says to run it again" "$out" "Couldn't download the sandbox files from https://github.com/.*run the same command again\.$" has
# The release: release.json lists the files' checksums, and its signature
# is checked with cosign first.
cp "$tmp/bundle.tar.gz" "$tmp/release-bundle"
good=$(sha256sum "$tmp/release-bundle" | cut -d' ' -f1)
curl() {
  local a o="" url=""
  for a in "$@"; do case "$a" in http*) url=$a ;; esac; done
  for a in "$@"; do
    if [ "$o" = 1 ]; then
      case "$url" in
        */release.json) printf '{\n  "version": "0.4.0",\n  "sandbox": {\n    "x86_64": "%s",\n    "aarch64": "%s"\n  }\n}\n' "$fake_sum" "$(printf '%064d' 1)" >"$a" ;;
        *.sigstore.json) echo '{}' >"$a" ;;
        *) cp "$tmp/release-bundle" "$a" ;;
      esac
      o=""
    fi
    [ "$a" = -o ] && o=1
  done
  return 0
}
cosign() { echo "$*" >"$tmp/cosign-args"; [ -z "${cosign_fails:-}" ] || { echo "none of the expected identities matched" >&2; return 1; }; }
WORK=$tmp/work2c BUNDLE_SHA256="" fake_sum=$good
mkdir -p "$WORK"
out=$( (fetch_bundle && ls "$WORK/bundle") 2>&1)
check "the release's signature is checked" "$out" "^→ Checking the release's signature…$" has
check "with cosign, as install.sh does" "$(cat "$tmp/cosign-args")" "verify-blob --bundle .*release.json.sigstore.json --certificate-identity-regexp \^https://github\\\\.com/upsetdev/pyo/.*--certificate-oidc-issuer https://token.actions.githubusercontent.com .*release.json$" has
check "a release's files that match are used" "$out" "vmlinux" has
WORK=$tmp/work2d fake_sum=$(printf '%064d' 2)
mkdir -p "$WORK"
out=$( (fetch_bundle) 2>&1)
check "a bad checksum says to run it again" "$out" "don't match their checksum. Run the same command again\.$" has
check "and shows no sha256sum output" "$out" "FAILED|WARNING" lacks
WORK=$tmp/work2e fake_sum=$good
mkdir -p "$WORK"
out=$( (cosign_fails=1 fetch_bundle && echo "went on") 2>&1)
check "a bad signature stops it" "$out" "signature doesn't check out" has
check "before the files are used" "$out" "went on" lacks
WORK=$tmp/work2f fake_sum=""
mkdir -p "$WORK"
out=$( (fetch_bundle) 2>&1)
check "a release without the checksums is refused" "$out" "doesn't list the sandbox files' checksum" has
unset -f curl cosign

# gVisor's files, for servers without KVM: checked against release.json's
# "sandboxGvisor" like the sandbox files against "sandbox".
mkdir -p "$tmp/g/gvisor-bin"
echo runsc >"$tmp/g/runsc" && echo sentry >"$tmp/g/gvisor-bin/gvisor_sentry"
tar -czf "$tmp/gvisor.tar.gz" -C "$tmp/g" runsc gvisor-bin
gv_good=$(sha256sum "$tmp/gvisor.tar.gz" | cut -d' ' -f1)
curl() {
  local a o="" url=""
  for a in "$@"; do case "$a" in http*) url=$a ;; esac; done
  echo "$url" >>"$tmp/urls"
  for a in "$@"; do
    if [ "$o" = 1 ]; then
      case "$url" in
        */release.json) printf '{\n  "version": "0.4.0",\n  "sandbox": {\n    "x86_64": "%s"\n  },\n  "sandboxGvisor": {\n    "x86_64": "%s",\n    "aarch64": "%s"\n  }\n}\n' "$(printf '%064d' 3)" "$gv_sum" "$(printf '%064d' 4)" >"$a" ;;
        *.sigstore.json) echo '{}' >"$a" ;;
        *) cp "$tmp/gvisor.tar.gz" "$a" ;;
      esac
      o=""
    fi
    [ "$a" = -o ] && o=1
  done
  return 0
}
cosign() { :; }
defaults
ARCH=x86_64 VERSION=0.4.0 LIB=$tmp/lib WORK=$tmp/work-gv1 gv_sum=$gv_good
mkdir -p "$WORK"
out=$( (add_gvisor && ls "$LIB" "$LIB/gvisor-bin") 2>&1)
check "gVisor comes from the release" "$(cat "$tmp/urls")" "/v0.4.0/pyo-sandbox-gvisor-linux-x86_64.tar.gz$" has
check "and is installed next to its gvisor-bin" "$out" "gvisor_sentry" has
check "with runsc" "$(cat "$LIB/runsc")" "^runsc$" has
check "release_sum reads sandboxGvisor" "$(release_sum sandboxGvisor)" "^$gv_good$" has
check "and still sandbox by default" "$(release_sum)" "^0{63}3$" has
WORK=$tmp/work-gv2 gv_sum=$(printf '%064d' 5)
mkdir -p "$WORK"
out=$( (add_gvisor && echo "went on") 2>&1)
check "gVisor that doesn't match is refused" "$out" "gVisor's files don't match their checksum" has
check "and goes no further" "$out" "went on" lacks
WORK=$tmp/work-gv3 VERSION="" DEV=""
mkdir -p "$WORK"
out=$( (fetch_gvisor) 2>&1)
check "unchecked gVisor needs --dev" "$out" "give --version X, or --dev" has
unset -f curl cosign
rm -f "$tmp/urls"

# ── A development build's files (--dev-commit) ──
# On ghcr.io: an anonymous token, the artifact's manifest at the commit,
# then each file's blob. dev-release.json lists the files' sums, and its
# signature must be the dev images workflow's on dev, exactly.
commit=$(printf 'a%.0s' {1..40})
out=$( (defaults; ETC=$tmp/etc; parse_args --pyo-url https://p.example --command-key "$ckey" --server sbs_a --name n --code "$code" --dev-commit "$commit" && echo "dev=$DEV_COMMIT version=$VERSION") 2>&1)
check "a development build's command parses" "$out" "^dev=$commit version=$" has
out=$( (defaults; ETC=$tmp/etc; parse_args --pyo-url https://p.example --command-key "$ckey" --server sbs_a --name n --code "$code" --dev-commit abc123) 2>&1)
check "--dev-commit takes a full hash" "$out" "40 hex digits" has
out=$( (defaults; ETC=$tmp/etc; parse_args --pyo-url https://p.example --command-key "$ckey" --server sbs_a --name n --code "$code" --dev-commit "$commit" --version 0.4.0) 2>&1)
check "not with --version" "$out" "not both" has
dev_json() { # $1: commit, $2: sandbox sum, $3: gVisor sum
  printf '{\n  "commit": "%s",\n  "version": "0.52.1",\n  "sandbox": {\n    "x86_64": "%s"\n  },\n  "sandboxGvisor": {\n    "x86_64": "%s"\n  }\n}\n' "$1" "$2" "$3"
}
rj=$(printf '1%.0s' {1..64}) rs=$(printf '2%.0s' {1..64})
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
        */manifests/*)
          [ -z "${no_manifest:-}" ] || return 22
          printf '{"schemaVersion":2,"mediaType":"application/vnd.oci.image.manifest.v1+json","layers":[{"mediaType":"application/vnd.oci.image.layer.v1.tar","digest":"sha256:%s","size":10,"annotations":{"org.opencontainers.image.title":"release.json"}},\n {"mediaType":"application/vnd.oci.image.layer.v1.tar","digest":"sha256:%s","size":2,"annotations":{"org.opencontainers.image.title":"release.json.sigstore.json"}}]}' "$rj" "$rs" >"$a" ;;
        */blobs/sha256:"$rj") dev_json "$dev_for" "$good" "$gv_good" >"$a" ;;
        */blobs/sha256:"$rs") echo '{}' >"$a" ;;
        */blobs/sha256:"$good") cp "$tmp/release-bundle" "$a" ;;
        */blobs/sha256:"$gv_good") cp "$tmp/gvisor.tar.gz" "$a" ;;
        *) return 22 ;;
      esac
      o=""
    fi
    [ "$a" = -o ] && o=1
  done
  return 0
}
cosign() { echo "$*" >"$tmp/cosign-args"; }
defaults
ARCH=x86_64 DEV_COMMIT=$commit LIB=$tmp/lib-dev WORK=$tmp/work-dev1 dev_for=$commit
mkdir -p "$WORK"
out=$( (fetch_bundle && fetch_gvisor && ls "$WORK/bundle" "$WORK/gvisor") 2>&1)
check "a development build's files are used" "$out" "vmlinux" has
check "with its gVisor" "$out" "runsc" has
check "from its commit's artifact on ghcr.io" "$(cat "$tmp/urls")" "^https://ghcr.io/v2/upsetdev/pyo-dev/release/manifests/$commit$" has
check "by the sums it lists" "$(cat "$tmp/urls")" "^https://ghcr.io/v2/upsetdev/pyo-dev/release/blobs/sha256:$good$" has
check "never from a release" "$(cat "$tmp/urls")" "releases/download|pyo\\.dev/" lacks
check "signed by the dev workflow on dev, exactly" "$(cat "$tmp/cosign-args")" "verify-blob --bundle .*release.json.sigstore.json --certificate-identity https://github.com/upsetdev/pyo/.github/workflows/dev-images.yml@refs/heads/dev --certificate-oidc-issuer https://token.actions.githubusercontent.com .*release.json$" has
rm -f "$tmp/urls"
WORK=$tmp/work-dev2 dev_for=$(printf 'b%.0s' {1..40})
mkdir -p "$WORK"
out=$( (fetch_bundle && echo "went on") 2>&1)
check "another commit's files are refused" "$out" "for another commit than aaaaaaaaaaaa" has
check "before they're used" "$out" "went on" lacks
WORK=$tmp/work-dev3 dev_for=$commit no_manifest=1
mkdir -p "$WORK"
out=$( (fetch_bundle) 2>&1)
check "a commit CI didn't publish says so" "$out" "ghcr.io has no sandbox files for the development build aaaaaaaaaaaa" has
no_manifest=""
cosign() { echo "none of the expected identities matched" >&2; return 1; }
WORK=$tmp/work-dev4
mkdir -p "$WORK"
out=$( (fetch_bundle && echo "went on") 2>&1)
check "a release's or a branch's signature isn't the dev one" "$out" "isn't the one Pyo's dev images workflow signed" has
check "and stops it" "$out" "went on" lacks
unset -f curl cosign dev_json
rm -f "$tmp/urls"

# ── Detection ──
defaults
WORK=$tmp/work3 JAIL_UID=998 JAIL_GID=997 BIN=$tmp/pyo-sandbox LIB=$tmp/lib-detect
mkdir -p "$WORK"
add_gvisor() { echo "Adding gVisor"; }
fake_detect() { # the daemon's `detect`, printing $1
  printf '#!/bin/sh\ncat <<JSON\n%s\nJSON\n' "$1" >"$BIN"
  chmod +x "$BIN"
}
fake_detect '{
  "runtime": "firecracker",
  "kvm": "native",
  "bootMs": 73,
  "arch": "x86_64",
  "cpus": 22,
  "checks": [
    {
      "name": "kvm",
      "ok": true,
      "detail": "runtime: none here"
    }
  ]
}'
out=$( (detect) 2>&1)
check "Firecracker on KVM is reported" "$out" "^● Firecracker on KVM. A test VM booted in 73 ms." has
check "the detection shows progress" "$out" "^→ Checking what this server can run…$" has
check "and no raw JSON" "$out" '"runtime"|[{}]' lacks
check "the detection gets this server's jail user" "$(detect_config)" '"jailUid": 998, "jailGid": 997' has
fake_detect '{
  "runtime": "none",
  "kvm": "none",
  "arch": "x86_64",
  "reason": "No usable KVM and gVisor is not installed."
}'
out=$( (detect && echo "went on") 2>&1)
check "a server that can run nothing stops before its code is used" "$out" "can't run sandboxes. No usable KVM and gVisor is not installed." has
check "and goes no further" "$out" "went on" lacks
fake_detect '{
  "runtime": "gvisor",
  "kvm": "none",
  "arch": "x86_64"
}'
out=$( (detect) 2>&1)
check "gVisor is reported" "$out" "gVisor, because this server has no usable KVM" has
check "a server without KVM gets gVisor first" "$out" "^Adding gVisor$" has
check "the detection gets runsc's path" "$(detect_config)" '"runsc": "[^"]*/runsc"' has
mkdir -p "$LIB" && touch "$LIB/runsc" && chmod +x "$LIB/runsc"
check "gVisor once is enough" "$( (detect) 2>&1)" "Adding gVisor" lacks
rm -rf "$LIB"
printf '#!/bin/sh\necho "kvm: permission denied" >&2\nexit 1\n' >"$BIN"
out=$( (detect && echo "went on") 2>&1)
check "a failed detection shows why" "$out" "kvm: permission denied" has
check "and says to run it again" "$out" "Couldn't check what this server can run. Run the same command again\.$" has
check "and stops" "$out" "went on" lacks

# ── Joining the tailnet ──
defaults
NAME=sbx-1 TS_AUTHKEY=tskey-auth-x PYO_URL=https://pyo.tail1234.ts.net
systemctl() { :; }
tailnet_lock_wait() { :; }
tailscale() {
  case "$1" in
    ip) [ ! -f "$tmp/ts-up" ] || echo 100.64.0.9 ;;
    up) echo "Some peers are advertising routes" >&2; [ -z "${ts_fails:-}" ] && touch "$tmp/ts-up" ;;
    status) printf '{\n  "Self": {\n    "HostName": "sbx-1",\n    "DNSName": "sbx-1.tail1234.ts.net.",\n    "Tags": ["tag:pyo"]\n  }\n}\n' ;;
  esac
  return 0
}
rm -f "$tmp/ts-up"
out=$( (join_tailnet && echo "ip=$TS_IP") 2>&1)
check "joining the tailnet shows progress" "$out" "^→ Joining your tailnet…$" has
check "and hides Tailscale's own output" "$out" "advertising" lacks
check "and gets this server's address" "$out" "^ip=100.64.0.9$" has
rm -f "$tmp/ts-up"
out=$( (ts_fails=1 join_tailnet) 2>&1)
check "a failed join says to run a fresh command" "$out" "didn't join your tailnet. Copy a fresh command from Pyo and run it again\.$" has
out=$( (TS_AUTHKEY="" join_tailnet) 2>&1)
check "no key, no join" "$out" "Not on your tailnet yet" has
# On a hosted Pyo: one of Pyo's on the team's tailnet, and its names there.
rm -f "$tmp/ts-up"
defaults
NAME=sbx-1 TS_AUTHKEY=tskey-auth-x PYO_URL=https://agent.pyo.example
ts_status='{
  "Version": "1.90.0",
  "Self": {
    "HostName": "sbx-1",
    "DNSName": "sbx-1.tail1234.ts.net.",
    "Tags": [
      "tag:pyo"
    ]
  },
  "CurrentTailnet": {
    "MagicDNSSuffix": "tail1234.ts.net"
  }
}'
tailscale() {
  case "$1" in
    ip) [ ! -f "$tmp/ts-up" ] || echo 100.64.0.9 ;;
    up) echo "$*" >"$tmp/ts-up-args"; touch "$tmp/ts-up" ;;
    status) echo "$ts_status" ;;
    cert) echo "$*" >"$tmp/ts-cert-args"; [ -z "${cert_fails:-}" ] || { echo "500 Internal Server Error: your Tailscale account does not support getting TLS certs" >&2; return 1; } ;;
  esac
  return 0
}
out=$( (join_tailnet && echo "ip=$TS_IP host=$TS_HOST name=$TS_NAME") 2>&1)
check "Hosted: it joins the tailnet with the key and its name" "$(cat "$tmp/ts-up-args")" "^up --authkey tskey-auth-x --hostname sbx-1 " has
check "Hosted: and gets its names there" "$out" "^ip=100.64.0.9 host=sbx-1 name=sbx-1.tail1234.ts.net$" has
ts_status='{"Self": {"HostName": "laptop", "DNSName": "laptop.tail9999.ts.net."}}'
out=$( (join_tailnet && echo "went on") 2>&1)
check "Hosted: a machine on a tailnet as someone else's isn't moved" "$out" "on a tailnet already, but not as one of Pyo's servers" has
check "Hosted: and goes no further" "$out" "went on" lacks
ETC=$tmp/etc-cert TS_NAME=sbx-1.tail1234.ts.net
out=$( (tailnet_cert) 2>&1)
check "Hosted: the certificate for its tailnet name" "$(cat "$tmp/ts-cert-args")" "^cert --cert-file $ETC/tailnet/cert.pem --key-file $ETC/tailnet/key.pem sbx-1.tail1234.ts.net$" has
check "Hosted: shows progress" "$out" "^→ Getting an HTTPS certificate for sbx-1.tail1234.ts.net…$" has
check "Hosted: then that it got it" "$out" "^✓ Got an HTTPS certificate for sbx-1.tail1234.ts.net$" has
check "Hosted: its folder is root's only" "$(stat -c %a "$ETC/tailnet")" "^700$" has
out=$( (cert_fails=1 tailnet_cert && echo "went on") 2>&1)
check "Hosted: no certificate says what to do" "$out" "Turn on HTTPS certificates in your tailnet's DNS settings, then run the same command again\.$" has
check "Hosted: and stops" "$out" "went on" lacks
CERT_UNIT=$tmp/pyo-sandbox-cert
write_cert_units
check "Hosted: a timer renews the certificate" "$(cat "$CERT_UNIT.timer")" "^OnUnitActiveSec=12h$" has
check "Hosted: with tailscale cert for its name" "$(cat "$CERT_UNIT.service")" "^ExecStart=/usr/bin/env tailscale cert --cert-file $ETC/tailnet/cert.pem --key-file $ETC/tailnet/key.pem sbx-1.tail1234.ts.net$" has
check "Hosted: its key stays root's" "$(cat "$CERT_UNIT.service")" "^UMask=0077$" has
unset -f systemctl tailscale tailnet_lock_wait

# ── Joining a hosted Pyo: the daemon joins over HTTPS ──
sleep() { :; }
defaults
ETC=$tmp/etc-out WORK=$tmp/work-out BIN=$tmp/pyo-sandbox-out PYO_URL=https://agent.pyo.example SERVER=sbs_abc123 NAME=sbx-1
CODE=$code COMMAND_KEY="$ckey" TS_IP=100.64.0.9 TS_HOST=sbx-1 TS_NAME=sbx-1.tail1234.ts.net JAIL_UID=998 JAIL_GID=997
mkdir -p "$WORK"
printf '{\n  "runtime": "firecracker"\n}\n' >"$WORK/capability.json"
# The daemon's join, stubbed: what it got, then its config, or a refusal.
cat >"$BIN" <<SH
#!/usr/bin/env bash
echo "\$*" >"$tmp/join-args"
f=\${@: -1}
stat -c %a "\$f" >"$tmp/join-mode"
cp "\$f" "$tmp/join-asked.json"
if [ -n "\${JOIN_FAILS:-}" ]; then
  echo "2026-11-24T10:00:00Z  WARN pyo_sandbox: not listed yet, asking again" >&2
  echo "Error: This join code expired. Make a new one in Pyo." >&2
  exit 1
fi
echo '{"serverId": "sbs_abc123", "outbound": {"pyoUrl": "https://agent.pyo.example"}}' >"$ETC/config.json"
SH
chmod +x "$BIN"
out=$( (join_outbound) 2>&1)
check "Hosted: the daemon joins with the join file" "$(cat "$tmp/join-args")" "^join --config $ETC/config.json --join $ETC/join.json$" has
check "Hosted: the code isn't in its arguments" "$(cat "$tmp/join-args")" "$code" lacks
check "Hosted: the join file is root's only" "$(cat "$tmp/join-mode")" "^600$" has
check "Hosted: and is gone after" "$(ls "$ETC")" "join.json" lacks
check "Hosted: it's valid JSON" "$(json_ok_early "$tmp/join-asked.json")" "^json$" has
check "Hosted: with Pyo, the server, code and command key" "$(cat "$tmp/join-asked.json")" "\"pyoUrl\": \"https://agent.pyo.example\", \"serverId\": \"sbs_abc123\", \"code\": \"$code\", \"commandKeys\": \"$ckey\"" has
check "Hosted: and its tailnet address and names" "$(cat "$tmp/join-asked.json")" "\"address\": \"100.64.0.9\", \"hostname\": \"sbx-1\", \"tailnetName\": \"sbx-1.tail1234.ts.net\", \"relay\": false, \"jailUid\": 998, \"jailGid\": 997, \"capability\": \{" has
check "Hosted: joining shows progress" "$out" "^→ Joining Pyo as sbx-1…$" has
check "Hosted: then that it joined" "$out" "^✓ Joined Pyo as sbx-1$" has
check "Hosted: it's in outbound mode from then on" "$( (PYO_URL=""; outbound && echo outbound) 2>&1)" "^outbound$" has
rm -f "$ETC/config.json"
out=$( (JOIN_FAILS=1 join_outbound && echo "went on") 2>&1)
check "Hosted: a refusal shows the daemon's last line" "$out" $'^✗ Joining Pyo as sbx-1\nError: This join code expired. Make a new one in Pyo.$' has
check "Hosted: and none of its log" "$out" "WARN|pyo_sandbox" lacks
check "Hosted: and stops" "$out" "went on" lacks
check "Hosted: the join file is gone after a refusal too" "$(ls "$ETC")" "join.json" lacks
check "Hosted: a server from the door isn't outbound" "$( (PYO_URL=""; outbound || echo door) 2>&1)" "^door$" has
unset -f sleep

# ── Starting the daemon ──
defaults
TS_IP=100.64.0.9 TS_NAME=sbx-1.tail1234.ts.net
systemctl() { :; }
journalctl() { echo "pyo-sandbox: bad config"; }
sleep() { SECONDS=$((SECONDS + ${1%.*})); }
curl() { echo "$*" >"$tmp/health-args"; [ -f "$tmp/up" ]; }
touch "$tmp/up"
out=$( (start_daemon && echo started) 2>&1)
check "a daemon that's up at once: nothing but done" "$out" "^started$" has
check "its health over HTTPS on its tailnet name" "$(cat "$tmp/health-args")" "--resolve sbx-1.tail1234.ts.net:7443:100.64.0.9 https://sbx-1.tail1234.ts.net:7443/v1/health$" has
check "and no log" "$out" "bad config" lacks
rm -f "$tmp/up"
out=$( (start_daemon && echo started) 2>&1)
check "a daemon that won't start shows progress" "$out" "^→ Starting the sandbox daemon…$" has
check "and that it failed" "$out" "^✗ Starting the sandbox daemon$" has
check "and its log" "$out" "pyo-sandbox: bad config" has
check "and says to run it again" "$out" "didn't start. Its last log lines are above. Run the same command again\.$" has
check "and doesn't go on" "$out" "started$" lacks
unset -f systemctl journalctl sleep curl

# ── The daemon's unit ──
defaults
UNIT=$tmp/pyo-sandbox.service
write_unit
unit=$(cat "$UNIT")
check "sandboxes outlive daemon restarts" "$unit" "^KillMode=process$" has
check "the unit runs the daemon with its config" "$unit" "^ExecStart=/usr/local/bin/pyo-sandbox serve --config /etc/pyo-sandbox/config.json$" has
check "it restarts" "$unit" "^Restart=always$" has

# ── This server's settings: the network and the edge ──
defaults
ETC=$tmp/etc3
mkdir -p "$ETC"
out=$( (parse_args "${args[@]}" --edge-domain SBX.Example.com. && echo "edge=$EDGE_DOMAIN") 2>&1)
check "an edge domain is taken in lowercase" "$out" "^edge=sbx.example.com$" has
out=$( (defaults; ETC=$tmp/etc3; parse_args "${args[@]}" --edge-domain 'sbx example') 2>&1)
check "an edge domain is a domain" "$out" "isn't a domain" has
out=$( (defaults; ETC=$tmp/etc3; parse_args "${args[@]}" --edge-cert /etc/x.pem) 2>&1)
check "a certificate goes with a domain" "$out" "go with --edge-domain" has
out=$( (defaults; ETC=$tmp/etc3; parse_args "${args[@]}" --edge-domain sbx.example.com --edge-key key.pem) 2>&1)
check "certificate paths are full paths" "$out" "isn't a full path" has
json_ok() { python3 -c 'import json,sys; json.load(open(sys.argv[1])); print("json")' "$1" 2>&1; }

defaults
ETC=$tmp/etc3
out=$(write_local_config 2>&1)
local_json=$(cat "$ETC/local.json")
check "the first run writes the network settings" "$local_json" '"network": \{"pool": "198.18.0.0/16", "dns": \["1.1.1.1", "8.8.8.8"\]' has
check "and no edge without a domain" "$local_json" '"edge"' lacks
check "the settings are valid JSON" "$(json_ok "$ETC/local.json")" "^json$" has
EDGE_DOMAIN=sbx.example.com
out=$(write_local_config 2>&1)
local_json=$(cat "$ETC/local.json")
check "the edge listens on 443 and 80" "$local_json" "\"edge\": \{\"domain\": \"sbx.example.com\", \"https\": \"0.0.0.0:443\", \"http\": \"0.0.0.0:80\", \"cert\": \"$ETC/edge/cert.pem\", \"key\": \"$ETC/edge/key.pem\"\}" has
check "it serves HTTP until there's a certificate" "$out" "http://<port>-<sandbox>.sbx.example.com until" has
check "it says where the certificate goes" "$out" "put a certificate for \*.sbx.example.com at $ETC/edge/cert.pem" has
check "the edge settings are valid JSON" "$(json_ok "$ETC/local.json")" "^json$" has
mkdir -p "$ETC/edge" && echo cert >"$ETC/edge/cert.pem" && echo key >"$ETC/edge/key.pem"
out=$(write_local_config 2>&1)
check "with the certificate, HTTPS on 443" "$(cat "$ETC/local.json")" '"https": "0.0.0.0:443", "http": "0.0.0.0:80"' has
check "and it says so" "$out" "served at https://<port>-<sandbox>.sbx.example.com" has
check "still valid JSON" "$(json_ok "$ETC/local.json")" "^json$" has
EDGE_DOMAIN=""
echo '{"edge": {"domain": "edited.example.com"}}' >"$ETC/local.json"
write_local_config
check "a run without a domain keeps the settings" "$(cat "$ETC/local.json")" "edited.example.com" has

# ── The firewall ──
ufw() {
  echo "ufw $*" >>"$tmp/ufw"
  [ "$1" = status ] && echo "Status: ${ufw_state:-active}"
  return 0
}
ufw_state=active
rm -f "$tmp/ufw"
firewall
check "ufw: the daemon over HTTPS on the tailnet" "$(cat "$tmp/ufw")" "ufw allow in on tailscale0 to any port 7443 proto tcp" has
check "ufw: the old plain HTTP port closes" "$(cat "$tmp/ufw")" "ufw delete allow in on tailscale0 to any port 7070 proto tcp" has
check "ufw: and isn't opened" "$(cat "$tmp/ufw")" "ufw allow in on tailscale0 to any port 7070" lacks
check "ufw: the edge's ports" "$(cat "$tmp/ufw")" "ufw allow 80/tcp comment Pyo sandbox edge" has
check "ufw: and 443" "$(cat "$tmp/ufw")" "ufw allow 443/tcp" has
echo '{"network": {}}' >"$ETC/local.json"
rm -f "$tmp/ufw"
firewall
check "ufw: no edge, no 80" "$(cat "$tmp/ufw")" "80/tcp" lacks
echo '{"edge": {"domain": "sbx.example.com"}}' >"$ETC/local.json"
ufw_state=inactive
rm -f "$tmp/ufw"
out=$(firewall 2>&1)
check "without ufw, it says which ports to open" "$out" "open TCP 80 and 443" has
check "and changes no firewall" "$(cat "$tmp/ufw")" "allow" lacks
unset -f ufw

# ── A server from the door: Update first ──
# main as root, with this server's config in $tmp/etc-door, up to the checks.
door_main() (
  check_system() { echo "went on"; }
  become_root() { :; }
  eval "real_$(declare -f defaults)"
  defaults() { real_defaults; ETC=$tmp/etc-door; }
  main "$@"
)
mkdir -p "$tmp/etc-door"
echo '{"serverId": "sbs_old", "listen": "100.64.0.9:7070", "keys": []}' >"$tmp/etc-door/config.json"
out=$(door_main --version 0.52.0 2>&1)
check "an update run on a server from the door says to press Update" "$out" "needs an update. Press Update on it in Pyo, then run the command it shows here\.$" has
check "and changes nothing" "$out" "went on" lacks
echo '{"serverId": "sbs_new", "outbound": {"pyoUrl": "https://pyo.tail1234.ts.net"}}' >"$tmp/etc-door/config.json"
out=$(door_main --version 0.52.0 2>&1)
check "an outbound server updates" "$out" "^went on$" has

# ── Without Tailscale ──
relay=(--pyo-url https://agent.pyo.example --server sbs_abc123 --name sbx-1 --code "$code" --no-tailscale --command-key "$ckey" --version 0.52.1)
out=$( (defaults; ETC=$tmp/etc-relay; parse_args "${relay[@]}" && no_tailscale && echo "parsed $SERVER without") 2>&1)
check "the command without Tailscale parses" "$out" "^parsed sbs_abc123 without$" has
out=$( (defaults; ETC=$tmp/etc-relay; parse_args "${relay[@]}" --tailscale-key tskey-auth-x) 2>&1)
check "and --tailscale-key with it is refused" "$out" "--tailscale-key and --no-tailscale don't go together. Copy the full command from Pyo\.$" has
mkdir -p "$tmp/etc-relay"
printf '{\n  "outbound": {\n    "pyoUrl": "https://agent.pyo.example",\n    "relay": true\n  }\n}\n' >"$tmp/etc-relay/config.json"
out=$( (defaults; ETC=$tmp/etc-relay; parse_args --version 0.52.1 && no_tailscale && echo without) 2>&1)
check "an update keeps the way the server joined" "$out" "^without$" has
out=$( (defaults; ETC=$tmp/etc-relay; parse_args "${cloud[@]}" && { no_tailscale || echo tailnet; }) 2>&1)
check "a command with a code and a key moves it onto the tailnet" "$out" "^tailnet$" has
rm -f "$tmp/etc-relay/config.json"

defaults
ETC=$tmp/etc-relay WORK=$tmp/work-relay PYO_URL=https://agent.pyo.example SERVER=sbs_abc123 NAME=sbx-1
CODE=$code COMMAND_KEY="$ckey" JAIL_UID=998 JAIL_GID=997 NO_TAILSCALE=1
mkdir -p "$WORK"
printf '{\n  "runtime": "firecracker"\n}\n' >"$WORK/capability.json"
join_file >"$tmp/join-relay.json"
check "the join file is valid JSON" "$(json_ok "$tmp/join-relay.json")" "^json$" has
check "it sends no tailnet address or names" "$(cat "$tmp/join-relay.json")" '"address": "", "hostname": "", "tailnetName": "", "relay": true' has
check "a tailnet join says it isn't one" "$( (NO_TAILSCALE=""; join_file) 2>&1)" '"relay": false' has

UNIT=$tmp/pyo-sandbox-relay.service
write_unit
check "the unit doesn't wait for Tailscale" "$(cat "$UNIT")" "tailscaled" lacks
check "but for the network" "$(cat "$UNIT")" "^After=network-online.target$" has

systemctl() { echo "systemctl $*" >>"$tmp/sys-relay"; }
CERT_UNIT=$tmp/cert-relay
mkdir -p "$ETC/tailnet" && touch "$CERT_UNIT.service" "$CERT_UNIT.timer" "$ETC/tailnet/cert.pem"
rm -f "$tmp/sys-relay"
remove_cert_units
check "off the tailnet: the certificate timer stops" "$(cat "$tmp/sys-relay")" "disable --now pyo-sandbox-cert.timer" has
check "and its units and certificate go" "$(ls "$tmp" "$ETC")" "cert-relay\.|^tailnet$" lacks
rm -f "$tmp/sys-relay"
remove_cert_units
check "and a second run does nothing" "$(cat "$tmp/sys-relay" 2>/dev/null)" "." lacks

ufw() {
  echo "ufw $*" >>"$tmp/ufw"
  [ "$1" = status ] && echo "Status: active"
  return 0
}
echo '{"network": {}}' >"$ETC/local.json"
rm -f "$tmp/ufw"
firewall
check "ufw: without Tailscale the daemon's port isn't opened" "$(cat "$tmp/ufw")" "ufw allow in on tailscale0" lacks
check "ufw: and closes if it was" "$(cat "$tmp/ufw")" "ufw delete allow in on tailscale0 to any port 7443 proto tcp" has
unset -f ufw

DATA=$tmp/data-relay
mkdir -p "$DATA"
systemctl() {
  case "$1" in
    show) echo 4242 ;;
    is-active) return 0 ;;
  esac
  return 0
}
curl() { echo "asked" >"$tmp/curl-relay"; return 1; }
journalctl() { echo "pyo-sandbox: can't reach Pyo"; }
sleep() { SECONDS=$((SECONDS + ${1%.*})); }
rm -f "$tmp/curl-relay"
echo 4242 >"$DATA/reported"
check "up once Pyo took a report from the daemon running now" "$( (daemon_up && echo up) 2>&1)" "^up$" has
check "with nothing asked over the tailnet" "$(cat "$tmp/curl-relay" 2>/dev/null)" "asked" lacks
echo 4141 >"$DATA/reported"
check "not on a report from the daemon before" "$( (daemon_up || echo down) 2>&1)" "^down$" has
out=$( (start_daemon && echo started) 2>&1)
check "a daemon that can't reach Pyo says so" "$out" "can't reach Pyo. Its last log lines are above. Check this server's internet connection and run the same command again\.$" has
check "and its last report note is cleared before it starts" "$(ls "$DATA")" "reported" lacks
unset -f systemctl curl journalctl sleep

# main up to the daemon, every step that changes the machine stubbed: what
# runs, in order.
flow_main() (
  for f in check_system fetch_bundle join_tailnet tailnet_cert make_user install_files detect \
    join_outbound write_local_config write_unit write_cert_units remove_cert_units firewall start_daemon; do
    eval "$f() { echo $f; }"
  done
  become_root() { :; }
  eval "real_$(declare -f defaults)"
  defaults() { real_defaults; ETC=$tmp/etc-flow; }
  main "$@"
)
mkdir -p "$tmp/etc-flow"
out=$(flow_main "${relay[@]}" 2>&1)
check "without Tailscale: no tailnet and no certificate" "$out" "^(join_tailnet|tailnet_cert|write_cert_units)$" lacks
check "without Tailscale: the certificate timer goes" "$out" "^remove_cert_units$" has
check "without Tailscale: it joins and starts" "$out" $'^join_outbound$' has
check "without Tailscale: and says where the terminal is" "$out" "^The terminal and files open in Pyo\.$" has
check "without Tailscale: and nothing about a tailnet" "$out" "tailnet" lacks
out=$(flow_main "${cloud[@]}" 2>&1)
check "with Tailscale: the tailnet, its certificate and its timer" "$(grep -E '^(join_tailnet|tailnet_cert|write_cert_units)$' <<<"$out" | tr '\n' ' ')" "^join_tailnet tailnet_cert write_cert_units $" has
check "with Tailscale: no line about Pyo" "$out" "open in Pyo" lacks

# ── sudo: the root shell gets the functions, SETTINGS and PYO_* ──
bin=$tmp/fakebin
mkdir -p "$bin"
cat >"$bin/id" <<'SH'
#!/bin/sh
[ "$1" = -u ] && [ -n "${FAKE_ROOT:-}" ] && { echo 0; exit 0; }
exec /usr/bin/id "$@"
SH
cat >"$bin/sudo" <<'SH'
#!/bin/sh
exec env FAKE_ROOT=1 "$@"
SH
chmod +x "$bin/id" "$bin/sudo"
# What runs after root, stubbed: it says what it got.
check_system() { echo "root: server=$SERVER key=$TAILSCALE_KEY version=$VERSION mirror=${PYO_RELEASES:-} ts=$TS_AUTHKEY"; exit 0; }
out=$(PATH="$bin:$PATH" PYO_RELEASES=https://mirror.example bash -c "$(declare -f); $(declare -p SETTINGS $SETTINGS); main \"\$@\"" sandbox.sh "${args[@]}" 2>&1)
check "sudo is asked" "$out" "Pyo needs root. Asking sudo" has
check "the root shell has the options, SETTINGS and PYO_*" "$out" "root: server=sbs_abc123 key=$TAILSCALE_KEY version=0.4.0 mirror=https://mirror.example ts=tskey-auth-x" has

[ "$failed" = 0 ] && echo "sandbox.sh: all checks passed"
exit "$failed"
