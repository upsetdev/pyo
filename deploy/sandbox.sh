#!/usr/bin/env bash
# Makes this machine a Pyo sandbox server: sandboxes run here as microVMs,
# outside any cluster. Pyo's "Add a sandbox server" gives you the command:
#
#   curl -fsSL https://your-pyo/install/sandbox.sh | bash -s -- \
#     --pyo-url https://pyo.tail1234.ts.net --command-key AbC... \
#     --server sbs_abc123 --name sbx-1 --code 9f2c... \
#     --tailscale-key tskey-auth-... --version 0.52.0
#
#   --pyo-url        Pyo's address: the server joins and gets its work
#                    over HTTPS, outbound only
#   --command-key    the keys Pyo signs its commands with
#   --server         this server's ID in Pyo
#   --name           its name on the tailnet
#   --code           a one-time join code, valid 15 minutes
#   --tailscale-key  joins the tailnet when the machine isn't on it yet
#   --no-tailscale   instead of --tailscale-key: the server joins Pyo with
#                    the code alone, and the terminal and files open
#                    through Pyo. Pyo gives this when the team has no
#                    Tailscale.
#   --version        the Pyo release whose sandbox files it installs
#   --dev-commit C   instead of --version: the sandbox files CI published
#                    for commit C of Pyo's dev branch (a development build
#                    of Pyo gives this). Checked against that commit's
#                    dev-release.json, signed by Pyo's dev images workflow.
#   --bundle X       the sandbox files from a file or URL instead of the
#                    release (PYO_SANDBOX_BUNDLE). Checked like the
#                    release's: against --bundle-sha256, else against the
#                    signed release.json of --version. --dev skips the
#                    check, for files you built yourself.
#   --edge-domain D  serve sandbox ports at <port>-<sandbox>.D on ports 80
#                    and 443 (PYO_SANDBOX_EDGE_DOMAIN). Needs a wildcard DNS
#                    record *.D pointing at this server.
#   --edge-cert F    the certificate for *.D (PEM, full chain). Default:
#                    /etc/pyo-sandbox/edge/cert.pem
#   --edge-key F     its private key. Default: /etc/pyo-sandbox/edge/key.pem
#   --gvisor-bundle X  gVisor's files from a file or URL instead of the
#                    release (PYO_SANDBOX_GVISOR_BUNDLE), for servers without
#                    KVM. Checked against the signed release.json of
#                    --version, or not at all with --dev.
#
# The server joins the tailnet with the key, gets an HTTPS certificate for
# its name there (renewed by a timer), and the daemon joins Pyo over HTTPS.
# Pyo never connects to it. It answers browsers and SDKs on the tailnet at
# https://<name>.<tailnet>.ts.net:7443.
#
# With --no-tailscale nothing about Tailscale is installed or changed, and
# nothing listens for browsers and SDKs: the daemon takes their calls
# through Pyo, on connections it opens to Pyo itself. The desktop and web
# pages of sandboxes need Tailscale. A run without a code keeps the way
# the server joined. A new command from Pyo moves it the other way: onto
# the tailnet, or off it (Tailscale itself stays then).
#
# Run it again with --version (or --dev-commit) to update the daemon. A server that has joined
# needs no code then. Running sandboxes keep running. A server that joined
# with --pyo before 0.52.0 needs the command from Update in Pyo instead:
# this script no longer takes --pyo.
#
# Or take it off this machine (sandboxes end, Tailscale stays):
#
#   curl -fsSL https://your-pyo/install/sandbox.sh | bash -s -- --uninstall
#
# It joins your tailnet (not with --no-tailscale), installs the daemon
# (pyo-sandbox), pyo-envd,
# Firecracker, its jailer and the guest kernel, and checks what this server
# can run: Firecracker where it has KVM, gVisor elsewhere. A server without
# KVM gets gVisor's runsc too, from pyo-sandbox-gvisor-linux-<arch>.tar.gz
# beside the sandbox files, and is checked again. Then the daemon trades
# the code for its config at Pyo, and starts. The daemon answers only on
# the tailnet, or nowhere without Tailscale.
#
# This server's own settings go in /etc/pyo-sandbox/local.json: the
# sandboxes' network (their address pool, DNS and blocked ranges) and, with
# --edge-domain, the edge proxy that serves sandbox ports on 80 and 443.
# Edit it and restart pyo-sandbox to change them. A run without
# --edge-domain keeps it as it is. HTTPS starts once the certificate and
# key are in place, without a restart. Pyo puts them there when your
# Cloudflare connection covers the domain. Otherwise put them there yourself.
# With ufw active, this opens 80 and 443 for the edge. Any other firewall
# in front of the server needs them open too.
#
# The sandbox files are checked before anything changes: release.json is
# checked against its Sigstore signature with cosign, as install.sh does
# (keyless, Pyo's release workflow at a v* tag), and the files against the
# SHA-256 it lists for this architecture.
#
# Everything is in functions and only the last line runs anything, so a
# download that stops halfway does nothing.
set -euo pipefail

# >>> pyo:progress (the same in deploy/install.sh, connect.sh, join.sh, scripts/pyo-up.sh and deploy/sandbox.sh)
# Steps, as a checklist. On a terminal, the step that runs ticks on one
# line ("→ Downloading k3s… 0:12"), then stays: done ("✓ Downloaded k3s
# 0:12", the time once it took a while), failed ("✗ Downloading k3s") or
# still going on its own ("● Starting the dashboard"), in color unless
# NO_COLOR is set. Elsewhere (piped, a CI log), no colors and no line
# drawn over: each step's line comes once (not again for a step with the
# same line), then with its time every 20 seconds while it runs, then how
# it ended (once for steps alike). progress_start MESSAGE, then
# progress_tick as often as it likes, then progress_end [ok|fail|wait]
# [WHAT IT DID]. And: say TEXT, a heading. ok_line TEXT, the last line
# once all went well. dot_line green|yellow|red|dim TEXT, how something
# is (running, starting, failed, stopped).
progress_color() { [ -t 1 ] && [ -z "${NO_COLOR:-}" ]; }
# progress_paint SGR TEXT: TEXT in that color, when there are colors (it
# prints itself: in $(...) there's never a terminal).
progress_paint() {
  if progress_color; then printf '\033[%sm%s\033[0m' "$1" "$2"; else printf '%s' "$2"; fi
}
progress_time() { printf '%d:%02d' $(($1 / 60)) $(($1 % 60)); }
say() { progress_paint 1 "→ $*"; echo; }
ok_line() { progress_paint '1;32' "✓ $*"; echo; }
dot_line() {
  local c=2
  case $1 in green) c=32 ;; yellow) c=33 ;; red) c=31 ;; esac
  progress_paint "$c" ●
  printf ' %s\n' "$2"
}
progress_start() {
  PROGRESS_MSG=$1 PROGRESS_T0=$SECONDS PROGRESS_NEXT=0
  progress_tick
}
progress_tick() {
  [ -n "${PROGRESS_MSG:-}" ] || return 0
  local t=$((SECONDS - PROGRESS_T0))
  if [ -t 1 ]; then
    printf '\r\033[K'
    progress_paint 36 →
    printf ' %s ' "$PROGRESS_MSG"
    progress_paint 2 "$(progress_time "$t")"
  elif [ "$t" -ge "$PROGRESS_NEXT" ]; then
    if [ "$PROGRESS_NEXT" -gt 0 ]; then
      printf '→ %s %s\n' "$PROGRESS_MSG" "$(progress_time "$t")"
    elif [ "$PROGRESS_MSG" != "${PROGRESS_LAST:-}" ]; then
      printf '→ %s\n' "$PROGRESS_MSG"
    fi
    PROGRESS_LAST=$PROGRESS_MSG PROGRESS_NEXT=$((t + 20))
  fi
  return 0
}
# What a step did, from what it was doing: "Downloading k3s…" is
# "Downloaded k3s".
progress_done() {
  local m=${1%…} w
  w=${m%% *}
  case $w in
    Applying) w=Applied ;; Building) w=Built ;; Checking) w=Checked ;;
    Connecting) w=Connected ;; Copying) w=Copied ;; Creating) w=Created ;;
    Deleting) w=Deleted ;; Downloading) w=Downloaded ;; Getting) w=Got ;;
    Installing) w=Installed ;; Joining) w=Joined ;; Moving) w=Moved ;;
    Removing) w=Removed ;; Restarting) w=Restarted ;; Setting) w=Set ;;
    Starting) w=Started ;; Stopping) w=Stopped ;; Updating) w=Updated ;;
    Waiting) w=Waited ;;
  esac
  printf '%s%s' "$w" "${m#"${m%% *}"}"
}
progress_end() {
  [ -n "${PROGRESS_MSG:-}" ] || return 0
  local t=$((SECONDS - PROGRESS_T0)) done=""
  [ ! -t 1 ] || printf '\r\033[K'
  [ "${1:-ok}" != ok ] || done=${2:-$(progress_done "$PROGRESS_MSG")}
  # The same step again (a file each): said once.
  if [ -n "$done" ] && [ "$done" = "${PROGRESS_DONE:-}" ]; then
    PROGRESS_MSG=""
    return 0
  fi
  PROGRESS_DONE=$done
  case ${1:-ok} in
    ok)
      progress_paint 32 ✓
      printf ' %s' "$done"
      ;;
    fail)
      progress_paint 31 "✗ ${PROGRESS_MSG%…}"
      t=0
      ;;
    *)
      progress_paint 33 ●
      printf ' %s' "${2:-${PROGRESS_MSG%…}}"
      ;;
  esac
  if [ "$t" -ge 5 ]; then
    printf ' '
    progress_paint 2 "$(progress_time "$t")"
  fi
  echo
  PROGRESS_MSG=""
}
# wait_until [-f] MESSAGE SECONDS COMMAND...: COMMAND every 2 seconds
# until it succeeds, or a failure once SECONDS have passed: the step goes
# on by itself ("●"), or with -f it failed ("✗"). Nothing to show when it
# succeeds at once.
wait_until() {
  local end=wait
  [ "$1" != -f ] || { end=fail; shift; }
  local msg=$1 limit=$2 t0=$SECONDS
  shift 2
  "$@" && return 0
  progress_start "$msg"
  until "$@"; do
    if [ $((SECONDS - t0)) -ge "$limit" ]; then
      progress_end "$end"
      return 1
    fi
    sleep 1
    progress_tick
    sleep 1
    progress_tick
  done
  progress_end
}
# quietly MESSAGE COMMAND...: COMMAND in the background, its output kept
# aside and shown only when it fails.
quietly() {
  local log pid rc=0
  log=$(mktemp)
  progress_start "$1"
  shift
  "$@" >"$log" 2>&1 </dev/null &
  pid=$!
  while kill -0 "$pid" 2>/dev/null; do
    sleep 1
    progress_tick
  done
  wait "$pid" || rc=$?
  if [ "$rc" = 0 ]; then progress_end; else progress_end fail; fi
  [ "$rc" = 0 ] || cat "$log" >&2
  rm -f "$log"
  return "$rc"
}
# <<< pyo:progress

# >>> pyo:repos (the same in connect.sh, join.sh, scripts/join-node.sh and deploy/sandbox.sh)
# Packages come from their vendors' repositories, whose signing keys are
# checked by fingerprint here: Tailscale's and NVIDIA's.
TAILSCALE_KEY=2596A99EAAB33821893C0A79458CA832957F5868
# shellcheck disable=SC2034 # for the GPU setup, which not every script has
NVIDIA_KEY=C95B321B61E88C1809C4F759DDCAE044F796ECB0
os_field() { sed -n "s/^$1=//p" /etc/os-release 2>/dev/null | tr -d '"' | head -n1; }
# signing_key URL FINGERPRINT FILE [armor]: the key with that fingerprint
# from URL into FILE (only that key), or an error.
signing_key() {
  local url=$1 fpr=$2 out=$3 g ok="" pm got="" i
  if ! command -v gpg >/dev/null; then
    if command -v apt-get >/dev/null; then
      apt-get update -qq && apt-get install -y -qq gnupg >/dev/null
    elif pm=$(command -v dnf || command -v yum); then
      "$pm" install -y -q gnupg2 >/dev/null
    fi || true
    command -v gpg >/dev/null || { echo "gpg is missing, so the signing key at $url can't be checked. Install gnupg and run this again." >&2; return 1; }
  fi
  g=$(mktemp -d)
  for i in 1 2 3 4; do
    curl -fsSL --proto '=https' --max-time 60 -o "$g/key" "$url" && got=1 && break
    [ "$i" = 4 ] || sleep 2
  done
  if [ -z "$got" ]; then
    echo "Couldn't download the signing key $url." >&2
  elif GNUPGHOME=$g gpg --batch --quiet --import "$g/key" 2>/dev/null &&
    GNUPGHOME=$g gpg --batch --with-colons --fingerprint "$fpr" 2>/dev/null | grep -qx "fpr:::::::::$fpr:" &&
    GNUPGHOME=$g gpg --batch ${4:+--armor} --export "$fpr" > "$g/out" && [ -s "$g/out" ]; then
    mkdir -p "$(dirname "$out")" && install -m 644 "$g/out" "$out" && ok=1
  else
    echo "The signing key at $url isn't the expected one ($fpr), so it won't be used." >&2
  fi
  GNUPGHOME=$g gpgconf --kill all >/dev/null 2>&1 || true
  rm -rf "$g"
  [ -n "$ok" ]
}
# Tailscale, unless it's installed: from Tailscale's repository with apt
# (Debian, Ubuntu and their derivatives) or dnf/yum (Fedora, RHEL and
# RHEL-compatible systems).
tailscale_install() {
  command -v tailscale >/dev/null && return 0
  local repo=https://pkgs.tailscale.com/stable id path="" code="" pm
  local other="Install Tailscale (https://tailscale.com/download/linux) and run this again."
  id=$(os_field ID)
  echo "Installing Tailscale from its package repository…"
  if command -v apt-get >/dev/null; then
    case "$id" in
      ubuntu | debian) path=$id code=$(os_field VERSION_CODENAME) ;;
      *)
        code=$(os_field UBUNTU_CODENAME) path=ubuntu
        [ -n "$code" ] || { code=$(os_field DEBIAN_CODENAME) path=debian; }
        ;;
    esac
    [ -n "$code" ] || { echo "Pyo can't tell which Debian or Ubuntu release this is. $other" >&2; exit 1; }
    signing_key "$repo/$path/$code.noarmor.gpg" "$TAILSCALE_KEY" /usr/share/keyrings/tailscale-archive-keyring.gpg || exit 1
    echo "deb [signed-by=/usr/share/keyrings/tailscale-archive-keyring.gpg] $repo/$path $code main" > /etc/apt/sources.list.d/tailscale.list
    apt-get update -qq && apt-get install -y -qq tailscale >/dev/null
  elif pm=$(command -v dnf || command -v yum); then
    case "$id" in
      fedora) path=fedora ;;
      rhel | centos | rocky | almalinux | ol) path=rhel/$(os_field VERSION_ID | cut -d. -f1) ;;
      *) echo "Pyo installs Tailscale on Fedora and RHEL-compatible systems, not $id. $other" >&2; exit 1 ;;
    esac
    signing_key "$repo/$path/repo.gpg" "$TAILSCALE_KEY" /etc/pki/rpm-gpg/RPM-GPG-KEY-tailscale armor || exit 1
    cat > /etc/yum.repos.d/tailscale.repo <<REPO
[tailscale-stable]
name=Tailscale stable
baseurl=$repo/$path/\$basearch
enabled=1
type=rpm
repo_gpgcheck=1
gpgcheck=1
gpgkey=file:///etc/pki/rpm-gpg/RPM-GPG-KEY-tailscale
REPO
    "$pm" install -y -q tailscale
  else
    echo "Pyo installs Tailscale with apt, dnf or yum, and this system has none. $other" >&2
    exit 1
  fi
  command -v tailscale >/dev/null || { echo "Tailscale didn't install (see above)." >&2; exit 1; }
}
# <<< pyo:repos

# >>> pyo:tailnet-lock (the same in connect.sh, join.sh and deploy/sandbox.sh)
# With Tailnet Lock on, a new machine waits until a signing device signs
# its key: the command to run there, then the wait (up to an hour).
tailnet_lock_wait() {
  local js key
  js=$(tailscale lock status --json 2>/dev/null) || return 0
  grep -Eq '"Enabled": *true' <<<"$js" || return 0
  grep -Eq '"NodeKeySigned": *true' <<<"$js" && return 0
  key=$(sed -n 's/^ *"NodeKey": *"\([^"]*\)".*/\1/p' <<<"$js" | head -n1)
  echo "Your tailnet has Tailnet Lock on. On a signing device, run:"
  echo "  tailscale lock sign $key"
  if wait_until "Waiting for the signature…" 3600 tailnet_signed; then
    echo "Signed."
    return 0
  fi
  echo "This machine isn't signed yet. Sign it and run this again." >&2
  exit 1
}
tailnet_signed() { tailscale lock status --json 2>/dev/null | grep -Eq '"NodeKeySigned": *true'; }
# <<< pyo:tailnet-lock

# >>> pyo:tailnet-host (the same in connect.sh, join.sh and deploy/sandbox.sh)
# A tailnet machine's address, from the MagicDNS name Pyo's commands give
# ("<host>.<tailnet>.ts.net"): its IPv4 from Tailscale's own list of the
# tailnet's machines, so it needn't resolve through DNS here, else from DNS.
# What k3s, the agent and the registry login keep is then the IP, which
# needs no DNS later either. An IP, or a name neither knows, as it is.
tailnet_host() {
  local h=$1 ip=""
  case "$h" in
    *.ts.net | *.ts.net.) ;;
    *) printf '%s\n' "$h"; return 0 ;;
  esac
  if command -v tailscale >/dev/null; then
    ip=$(tailscale ip -4 "${h%.}." 2>/dev/null | head -n1 || true)
  fi
  [ -n "$ip" ] || ip=$(getent ahostsv4 "${h%.}" 2>/dev/null | awk 'NR == 1 { print $1 }' || true)
  printf '%s\n' "${ip:-$h}"
}
# "host:port" with the host as tailnet_host has it.
tailnet_hostport() {
  case "$1" in
    *:*) printf '%s:%s\n' "$(tailnet_host "${1%:*}")" "${1##*:}" ;;
    *) tailnet_host "$1" ;;
  esac
}
# <<< pyo:tailnet-host

# release.json is signed by Pyo's release workflow (cosign sign-blob,
# keyless), as install.sh checks it. cosign: the one on this machine, or
# else this pinned release of it, itself checked against its SHA-256.
COSIGN_VERSION=v3.1.4
COSIGN_SHA256_AMD64=424e2c97d0b45fd7a6b608a87f090f35633f4c23ece5f092d48bba11aaf4bbfa
COSIGN_SHA256_ARM64=ade83b7aac62e131cacfe96d958948b2150cc9efec46a570a2649b8e27dedad2
RELEASE_SIGNER='^https://github\.com/upsetdev/pyo/\.github/workflows/release\.yml@refs/tags/v'
RELEASE_ISSUER=https://token.actions.githubusercontent.com
# A development build's files (--dev-commit): on ghcr.io, in the OCI
# artifact DEV_FILES:<commit>, which .github/workflows/dev-images.yml
# publishes for each commit on dev and signs as itself on dev. They're no
# release: a release's signature is release.yml's at a v* tag.
DEV_FILES=upsetdev/pyo-dev/release
DEV_SIGNER=https://github.com/upsetdev/pyo/.github/workflows/dev-images.yml@refs/heads/dev

defaults() {
  SERVER="" NAME="" CODE="" VERSION=${PYO_VERSION:-} BUNDLE=${PYO_SANDBOX_BUNDLE:-}
  BUNDLE_SHA256=${PYO_SANDBOX_BUNDLE_SHA256:-} DEV=${PYO_SANDBOX_DEV:-}
  GVISOR_BUNDLE=${PYO_SANDBOX_GVISOR_BUNDLE:-} RUNTIME="" KVM="" BOOT="" REASON=""
  TS_AUTHKEY=${TS_AUTHKEY:-} UNINSTALL="" PYO_URL="" COMMAND_KEY="" DEV_COMMIT=""
  NO_TAILSCALE="" TS_FLAG=""
  RELEASES=${PYO_RELEASES:-https://github.com/upsetdev/pyo/releases/download}
  LIB=/usr/local/lib/pyo-sandbox BIN=/usr/local/bin/pyo-sandbox
  ETC=/etc/pyo-sandbox DATA=/var/lib/pyo-sandbox
  UNIT=/etc/systemd/system/pyo-sandbox.service
  OLD_PORT=7070 WORK="" TS_IP="" JAIL_UID="" JAIL_GID=""
  TLS_PORT=7443 TS_NAME="" TS_HOST=""
  CERT_UNIT=/etc/systemd/system/pyo-sandbox-cert
  EDGE_DOMAIN=${PYO_SANDBOX_EDGE_DOMAIN:-} EDGE_CERT="" EDGE_KEY=""
  EDGE_HTTP=80 EDGE_HTTPS=443
}

fail() {
  progress_end fail
  printf 'Error: %s\n' "$*" >&2
  exit 1
}

parse_args() {
  while [ $# -gt 0 ]; do
    case "$1" in
      --pyo) needs_update ;;
      --pyo-url) PYO_URL="${2:-}"; shift 2 ;;
      --command-key) COMMAND_KEY="${2:-}"; shift 2 ;;
      --server) SERVER="${2:-}"; shift 2 ;;
      --name) NAME="${2:-}"; shift 2 ;;
      --code) CODE="${2:-}"; shift 2 ;;
      --tailscale-key) TS_AUTHKEY="${2:-}" TS_FLAG=1; shift 2 ;;
      --no-tailscale) NO_TAILSCALE=1; shift ;;
      --version) VERSION="${2:-}"; shift 2 ;;
      --dev-commit) DEV_COMMIT="${2:-}"; shift 2 ;;
      --bundle) BUNDLE="${2:-}"; shift 2 ;;
      --bundle-sha256) BUNDLE_SHA256="${2:-}"; shift 2 ;;
      --gvisor-bundle) GVISOR_BUNDLE="${2:-}"; shift 2 ;;
      --dev) DEV=1; shift ;;
      --edge-domain) EDGE_DOMAIN="${2:-}"; shift 2 ;;
      --edge-cert) EDGE_CERT="${2:-}"; shift 2 ;;
      --edge-key) EDGE_KEY="${2:-}"; shift 2 ;;
      --uninstall) UNINSTALL=1; shift ;;
      -h | --help)
        echo "Usage: sandbox.sh --pyo-url URL --command-key KEYS --server ID --name NAME --code CODE --version X --tailscale-key KEY"
        echo "                  [--no-tailscale instead of --tailscale-key]"
        echo "                  [--dev-commit COMMIT instead of --version]"
        echo "                  [--bundle FILE|URL [--bundle-sha256 SUM | --dev]] [--gvisor-bundle FILE|URL]"
        echo "                  [--edge-domain DOMAIN [--edge-cert FILE] [--edge-key FILE]]"
        echo "       sandbox.sh --uninstall"
        exit 0
        ;;
      *) echo "Unknown option: $1" >&2; exit 2 ;;
    esac
  done
  [ -n "$UNINSTALL" ] && return 0
  [ -z "$NO_TAILSCALE" ] || [ -z "$TS_FLAG" ] ||
    fail "--tailscale-key and --no-tailscale don't go together. Copy the full command from Pyo."
  EDGE_DOMAIN=${EDGE_DOMAIN%.} EDGE_DOMAIN=${EDGE_DOMAIN,,}
  [ -z "$EDGE_DOMAIN" ] || [[ $EDGE_DOMAIN =~ ^([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z][a-z0-9-]{0,62}$ ]] || fail "\"$EDGE_DOMAIN\" isn't a domain, like sbx.example.com."
  [ -n "$EDGE_DOMAIN" ] || [ -z "$EDGE_CERT$EDGE_KEY" ] || fail "--edge-cert and --edge-key go with --edge-domain."
  local f
  for f in "$EDGE_CERT" "$EDGE_KEY"; do
    [ -z "$f" ] || [[ $f == /* && $f != *[\"\\]* ]] || fail "\"$f\" isn't a full path, like /etc/ssl/sbx.pem."
  done
  VERSION=${VERSION#v}
  [ -n "$VERSION$DEV_COMMIT" ] || [ -n "$BUNDLE" ] || fail "Give the Pyo release with --version, like 0.4.0. Copy the full command from Pyo."
  [ -z "$VERSION" ] || [ -z "$DEV_COMMIT" ] || fail "Give --version or --dev-commit, not both. Copy the full command from Pyo."
  [ -z "$DEV_COMMIT" ] || [[ $DEV_COMMIT =~ ^[0-9a-f]{40}$ ]] || fail "--dev-commit takes a full commit hash: 40 hex digits. Copy the full command from Pyo."
  BUNDLE_SHA256=${BUNDLE_SHA256,,}
  [ -z "$BUNDLE_SHA256" ] || [[ $BUNDLE_SHA256 =~ ^[0-9a-f]{64}$ ]] || fail "--bundle-sha256 takes the files' SHA-256: 64 hex digits."
  [ -z "$BUNDLE" ] || [ -n "$BUNDLE_SHA256$VERSION$DEV_COMMIT$DEV" ] ||
    fail "--bundle needs a checksum to check it against: --bundle-sha256 SUM, or --version X for a release's files. For files you built yourself, add --dev."
  [ -z "$VERSION" ] || [[ $VERSION =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]] || fail "\"$VERSION\" isn't a release version, like 0.4.0."
  if [ -z "$CODE" ] && joined; then
    return 0
  fi
  [ -n "$PYO_URL" ] && [ -n "$SERVER" ] && [ -n "$NAME" ] && [ -n "$CODE" ] && [ -n "$COMMAND_KEY" ] ||
    fail "Copy the full command from Pyo: it has --pyo-url, --command-key, --server, --name and --code."
  PYO_URL=${PYO_URL%/}
  [[ $PYO_URL =~ ^https://[A-Za-z0-9.-]+(:[0-9]{1,5})?(/[A-Za-z0-9._~/-]*)?$ ]] ||
    tailnet_url "$PYO_URL" ||
    { [ -n "$DEV" ] && [[ $PYO_URL =~ ^http://[A-Za-z0-9.-]+(:[0-9]{1,5})?(/[A-Za-z0-9._~/-]*)?$ ]]; } ||
    fail "\"$PYO_URL\" isn't Pyo's HTTPS address. Copy the full command from Pyo."
  [[ $COMMAND_KEY =~ ^[A-Za-z0-9_-]{16,128}(,[A-Za-z0-9_-]{16,128}){0,7}$ ]] || fail "The command key is wrong. Copy the full command from Pyo."
  [[ $SERVER =~ ^[a-z0-9_]{1,64}$ ]] || fail "\"$SERVER\" isn't a sandbox server ID."
  [[ $CODE =~ ^[0-9a-f]{16,256}$ ]] || fail "The join code is wrong. Copy the full command from Pyo."
  [[ $NAME =~ ^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$ ]] || fail "\"$NAME\" isn't a server name: lowercase letters, digits and dashes."
}

# Plain http:// to a tailnet IPv4 address (100.64.0.0/10): a self-hosted
# Pyo before it has its HTTPS name. WireGuard encrypts it.
tailnet_url() {
  [[ $1 =~ ^http://100\.([0-9]{1,3})\.[0-9]{1,3}\.[0-9]{1,3}(:[0-9]{1,5})?$ ]] &&
    [ "${BASH_REMATCH[1]}" -ge 64 ] && [ "${BASH_REMATCH[1]}" -le 127 ]
}

# Joined before: the daemon's config is there.
joined() { [ -s "${ETC:-/etc/pyo-sandbox}/config.json" ]; }

# Whether this server works without Tailscale: joining that way now
# (--no-tailscale), or, on a run without a code, joined that way before.
# A command with a code always says which way it joins.
no_tailscale() {
  [ -n "$NO_TAILSCALE" ] && return 0
  [ -z "$CODE" ] && grep -Eq '"relay": *true' "${ETC:-/etc/pyo-sandbox}/config.json" 2>/dev/null
}

# A server that joined at Pyo's tailnet door before 0.52.0 (--pyo): Pyo
# no longer calls it, and this script no longer joins that way.
needs_update() {
  fail "This server joined Pyo the old way and needs an update. Press Update on it in Pyo, then run the command it shows here."
}

# Root, or again with sudo. Piped from curl there's no file to run again, so
# the script travels as its functions plus the settings it sets outside them
# (SETTINGS, which scripts/sandbox.test.sh checks against the script). sudo
# clears the environment, so every PYO_* variable goes along too.
SETTINGS="TAILSCALE_KEY NVIDIA_KEY COSIGN_VERSION COSIGN_SHA256_AMD64 COSIGN_SHA256_ARM64 RELEASE_SIGNER RELEASE_ISSUER DEV_FILES DEV_SIGNER"
become_root() {
  [ "$(id -u)" = 0 ] && return 0
  command -v sudo >/dev/null || fail "Run this as root (there's no sudo)."
  say "Pyo needs root. Asking sudo"
  local keep=() v settings
  for v in $(compgen -e -X '!PYO_*'); do keep+=("$v=${!v}"); done
  # shellcheck disable=SC2086 # a list of names
  settings=$(declare -p SETTINGS $SETTINGS)
  # shellcheck disable=SC2016 # expanded by the new shell
  exec sudo env "${keep[@]}" TS_AUTHKEY="$TS_AUTHKEY" \
    bash -c "$settings; $(declare -f); main \"\$@\"" sandbox.sh "$@"
}

check_system() {
  [ "$(uname -s)" = Linux ] || fail "Sandbox servers run Linux, and this is $(uname -s)."
  case "$(uname -m)" in
    x86_64 | amd64) ARCH=x86_64 ;;
    aarch64 | arm64) ARCH=aarch64 ;;
    *) fail "Sandbox servers are x86-64 or arm64, and this is $(uname -m)." ;;
  esac
  local tool
  for tool in curl tar sha256sum systemctl mkfs.ext4 debugfs; do
    command -v "$tool" >/dev/null || fail "$tool is missing. Install it and run this again."
  done
  if command -v k3s >/dev/null || [ -d /var/lib/rancher/k3s ]; then
    fail "This machine runs k3s, so it's a cluster's server. Sandbox servers run nothing else: use another machine."
  fi
}

# Where the release keeps its files.
release_url() { printf '%s/v%s/%s\n' "$RELEASES" "$VERSION" "$1"; }
# The sandbox server's files for this architecture.
bundle_url() { release_url "pyo-sandbox-linux-$ARCH.tar.gz"; }

# cosign, into $COSIGN: this machine's, or the pinned one for its
# architecture, checked against its SHA-256 first.
find_cosign() {
  COSIGN=$(command -v cosign || true)
  [ -z "$COSIGN" ] || return 0
  local arch=amd64 sum=$COSIGN_SHA256_AMD64
  [ "$ARCH" != aarch64 ] || { arch=arm64; sum=$COSIGN_SHA256_ARM64; }
  quietly "Downloading the tool that checks it…" curl -fsSL --proto '=https' --retry 3 --max-time 300 -o "$WORK/cosign" \
    "https://github.com/sigstore/cosign/releases/download/$COSIGN_VERSION/cosign-linux-$arch" ||
    fail "Couldn't download cosign, which checks the release's signature. Run the same command again."
  [ "$(sha256sum "$WORK/cosign" | cut -d' ' -f1)" = "$sum" ] ||
    fail "The downloaded cosign doesn't match the expected checksum, so it won't run."
  chmod 755 "$WORK/cosign"
  COSIGN=$WORK/cosign
}

# The release's release.json, once its signature checks out: the one Pyo's
# release workflow signed (cosign sign-blob, keyless), as install.sh checks
# it. Nothing in it is used before.
release_json() {
  local f
  for f in release.json release.json.sigstore.json; do
    quietly "Downloading the release's checksums…" curl -fsSL --proto '=https,http' --retry 3 -o "$WORK/$f" "$(release_url "$f")" ||
      fail "Couldn't download $f of Pyo $VERSION. Check this machine's internet connection and run the same command again."
  done
  find_cosign
  quietly "Checking the release's signature…" "$COSIGN" verify-blob --bundle "$WORK/release.json.sigstore.json" \
    --certificate-identity-regexp "$RELEASE_SIGNER" --certificate-oidc-issuer "$RELEASE_ISSUER" "$WORK/release.json" ||
    fail "release.json's signature doesn't check out: it isn't the one Pyo's release workflow signed. Nothing was changed."
}

# A development build's dev-release.json, once its signature checks out:
# the one .github/workflows/dev-images.yml signed on dev (exactly that
# identity), for this commit. It's an OCI artifact on ghcr.io, which
# anyone may pull with an anonymous token. Its manifest names each file's
# blob (oras: "org.opencontainers.image.title").
dev_release_json() {
  local short=${DEV_COMMIT:0:12} f digest
  local none="ghcr.io has no sandbox files for the development build $short. CI publishes them for commits on dev that pass. Use a build of a newer commit, or a release."
  # No token: the files aren't there (or aren't public), or ghcr.io
  # didn't answer.
  DEV_TOKEN=$(curl -fsS --proto '=https' --retry 3 "https://ghcr.io/token?scope=repository:$DEV_FILES:pull" | sed -n 's/.*"token":"\([^"]*\)".*/\1/p') || DEV_TOKEN=""
  [ -n "$DEV_TOKEN" ] || fail "$none"
  quietly "Downloading the development build's checksums…" dev_get "manifests/$DEV_COMMIT" "$WORK/dev-manifest.json" || fail "$none"
  for f in release.json release.json.sigstore.json; do
    digest=$(tr -d ' \n\r\t' <"$WORK/dev-manifest.json" |
      grep -o '"digest":"sha256:[0-9a-f]\{64\}","size":[0-9]*,"annotations":{[^}]*"org.opencontainers.image.title":"'"$f"'"' |
      sed -n 's/^"digest":"\(sha256:[0-9a-f]*\)".*/\1/p' | head -n1)
    [ -n "$digest" ] || fail "The development build $short has no $f. Use a build of a newer commit, or a release."
    dev_get "blobs/$digest" "$WORK/$f" ||
      fail "Couldn't download $f of the development build $short. Run the same command again."
  done
  find_cosign
  quietly "Checking the development build's signature…" "$COSIGN" verify-blob --bundle "$WORK/release.json.sigstore.json" \
    --certificate-identity "$DEV_SIGNER" --certificate-oidc-issuer "$RELEASE_ISSUER" "$WORK/release.json" ||
    fail "The development build's signature doesn't check out: it isn't the one Pyo's dev images workflow signed. Nothing was changed."
  grep -qx "  \"commit\": \"$DEV_COMMIT\"," "$WORK/release.json" ||
    fail "The development build's files are for another commit than $short. Nothing was changed."
}

# One of DEV_FILES' manifests or blobs (by digest) into a file. A blob
# redirects to GitHub's storage, which gets no token.
dev_get() {
  curl -fsSL --proto '=https' --proto-redir '=https' --retry 3 -H "Authorization: Bearer $DEV_TOKEN" \
    -H 'Accept: application/vnd.oci.image.manifest.v1+json' -o "$2" "https://ghcr.io/v2/$DEV_FILES/$1"
}

# The signed checksums the files are checked against: the release.json
# of --version, or with --dev-commit that commit's dev-release.json (in
# $WORK/release.json too).
signed_sums() {
  [ ! -s "$WORK/release.json" ] || return 0
  if [ -n "$DEV_COMMIT" ]; then dev_release_json; else release_json; fi
}

# What the checksums are of, for messages.
sums_of() { if [ -n "$DEV_COMMIT" ]; then echo "The development build ${DEV_COMMIT:0:12}"; else echo "Pyo $VERSION"; fi; }

# The SHA-256 of this architecture's files under a key of release.json:
# "sandbox" (the default) or "sandboxGvisor". scripts/release-manifest.ts
# writes it pretty-printed.
release_sum() {
  local key=${1:-sandbox}
  sed -n '/^  "'"$key"'": {/,/^  }/s/^    "'"$ARCH"'": "\([0-9a-f]\{64\}\)",*$/\1/p' "$WORK/release.json" | head -n1
}

# The sandbox server's files, checked, before anything changes:
# pyo-sandbox, pyo-envd, firecracker, jailer and vmlinux. The release's are
# checked against its signed release.json. Files from --bundle against
# --bundle-sha256, or the release.json of --version, or not at all with
# --dev. With --dev-commit, that commit's, checked against its
# dev-release.json.
fetch_bundle() {
  local tgz=$WORK/bundle.tar.gz src=$BUNDLE sum=$BUNDLE_SHA256
  if [ -z "$sum" ] && [ -n "$VERSION$DEV_COMMIT" ] && [ -z "$DEV" ]; then
    signed_sums
    sum=$(release_sum)
    [ -n "$sum" ] || fail "$(sums_of) doesn't list the sandbox files' checksum, so they can't be checked. Use a newer release."
  fi
  if [ -n "$src" ] && [ -f "$src" ]; then
    cp "$src" "$tgz"
  elif [ -z "$src" ] && [ -n "$DEV_COMMIT" ] && [ -n "$sum" ]; then
    quietly "Downloading the sandbox files…" dev_get "blobs/sha256:$sum" "$tgz" ||
      fail "Couldn't download the development build's sandbox files from ghcr.io. Run the same command again."
  else
    # The release's own: .github/workflows/sandbox.yml packs it with
    # crates/pyo-sandbox/scripts/bundle.sh.
    [ -n "$src" ] || src=$(bundle_url)
    quietly "Downloading the sandbox files…" curl -fsSL --proto '=https,http' --retry 3 -o "$tgz" "$src" ||
      fail "Couldn't download the sandbox files from $src. Check this machine's internet connection and run the same command again."
  fi
  if [ -n "$sum" ]; then
    echo "$sum  $tgz" | sha256sum -c --quiet - >/dev/null 2>&1 ||
      fail "The sandbox files don't match their checksum. Run the same command again."
  else
    echo "The sandbox files aren't checked (--dev)."
  fi
  mkdir -p "$WORK/bundle"
  tar -xzf "$tgz" -C "$WORK/bundle" 2>/dev/null || fail "The sandbox files aren't a .tar.gz. Check --bundle, or run the same command again."
  local f
  for f in pyo-sandbox pyo-envd firecracker jailer vmlinux; do
    [ -s "$WORK/bundle/$f" ] || fail "The sandbox files have no $f."
  done
}

# gVisor's runsc and its gvisor-bin/, checked, for a server without KVM:
# the release's against its signed release.json, files from
# --gvisor-bundle the same way, or not at all with --dev.
fetch_gvisor() {
  local tgz=$WORK/gvisor.tar.gz src=$GVISOR_BUNDLE sum=""
  if [ -z "$DEV" ]; then
    [ -n "$VERSION$DEV_COMMIT" ] || fail "gVisor's files are checked against a release: give --version X, or --dev for files you built yourself."
    signed_sums
    sum=$(release_sum sandboxGvisor)
    [ -n "$sum" ] || fail "$(sums_of) doesn't list gVisor's checksum, so it can't be checked. Use a newer release."
  fi
  if [ -n "$src" ] && [ -f "$src" ]; then
    cp "$src" "$tgz"
  elif [ -z "$src" ] && [ -n "$DEV_COMMIT" ] && [ -n "$sum" ]; then
    quietly "Downloading gVisor…" dev_get "blobs/sha256:$sum" "$tgz" ||
      fail "Couldn't download the development build's gVisor files from ghcr.io. Run the same command again."
  else
    [ -n "$src" ] || src=$(release_url "pyo-sandbox-gvisor-linux-$ARCH.tar.gz")
    quietly "Downloading gVisor…" curl -fsSL --proto '=https,http' --retry 3 -o "$tgz" "$src" ||
      fail "Couldn't download gVisor from $src. Check this machine's internet connection and run the same command again."
  fi
  if [ -n "$sum" ]; then
    echo "$sum  $tgz" | sha256sum -c --quiet - >/dev/null 2>&1 ||
      fail "gVisor's files don't match their checksum. Run the same command again."
  else
    echo "gVisor's files aren't checked (--dev)."
  fi
  rm -rf "$WORK/gvisor" && mkdir -p "$WORK/gvisor"
  tar -xzf "$tgz" -C "$WORK/gvisor" 2>/dev/null || fail "gVisor's files aren't a .tar.gz. Run the same command again."
  [ -s "$WORK/gvisor/runsc" ] && [ -d "$WORK/gvisor/gvisor-bin" ] || fail "gVisor's files have no runsc."
}

# runsc finds gvisor-bin/ next to itself. Into place by rename, so running
# sandboxes keep the binaries they started with.
install_gvisor() {
  install -d -m 755 "$LIB"
  rm -rf "$LIB/.gvisor-bin.new"
  cp -R "$WORK/gvisor/gvisor-bin" "$LIB/.gvisor-bin.new"
  rm -rf "$LIB/gvisor-bin" && mv "$LIB/.gvisor-bin.new" "$LIB/gvisor-bin"
  install -m 755 "$WORK/gvisor/runsc" "$LIB/.runsc.new" && mv -f "$LIB/.runsc.new" "$LIB/runsc"
}

add_gvisor() {
  fetch_gvisor
  install_gvisor
}

join_tailnet() {
  command -v tailscale >/dev/null || quietly "Installing Tailscale…" tailscale_install ||
    fail "Tailscale didn't install. Run the same command again."
  systemctl enable --now tailscaled >/dev/null 2>&1 || fail "Tailscale didn't start. Run the same command again."
  if [ -z "$(tailscale ip -4 2>/dev/null)" ]; then
    [ -n "$TS_AUTHKEY" ] || fail "Not on your tailnet yet: copy the full command from Pyo."
    quietly "Joining your tailnet…" tailscale up --authkey "$TS_AUTHKEY" ${NAME:+--hostname "$NAME"} --timeout 120s || true
  fi
  tailnet_lock_wait
  TS_IP=$(tailscale ip -4 2>/dev/null | head -n1 || true)
  [ -n "$TS_IP" ] || fail "This machine didn't join your tailnet. Copy a fresh command from Pyo and run it again."
  tailnet_self
}

# The server is one of Pyo's on the team's tailnet (tag:pyo), and its
# names there into TS_HOST and TS_NAME. A machine that was on another
# tailnet before isn't moved.
tailnet_self() {
  local js
  js=$(tailscale status --json --peers=false 2>/dev/null || true)
  grep -q '"tag:pyo"' <<<"$js" ||
    fail "This machine is on a tailnet already, but not as one of Pyo's servers. Run tailscale logout, then the same command again."
  TS_HOST=$(sed -n 's/^ *"HostName": *"\([^"]*\)".*/\1/p' <<<"$js" | head -n1)
  TS_NAME=$(sed -n 's/^ *"DNSName": *"\([^"]*\)".*/\1/p' <<<"$js" | head -n1)
  TS_NAME=${TS_NAME%.}
  [ -n "$TS_HOST" ] && [[ $TS_NAME == *.* ]] || fail "This machine has no name on your tailnet yet. Run the same command again in a minute."
}

# Whether this server works for Pyo over HTTPS: joining now, or joined
# that way, from its config. Every server since 0.52.0.
outbound() { [ -n "$PYO_URL" ] || grep -q '"outbound"' "$ETC/config.json" 2>/dev/null; }

# The HTTPS certificate for the server's tailnet name, where the
# daemon serves browsers on the tailnet (:7443). The daemon picks up a new
# one by itself.
cert_get() {
  install -d -m 700 "$ETC/tailnet"
  (umask 077 && tailscale cert --cert-file "$ETC/tailnet/cert.pem" --key-file "$ETC/tailnet/key.pem" "$TS_NAME")
}
tailnet_cert() {
  quietly "Getting an HTTPS certificate for $TS_NAME…" cert_get ||
    fail "Couldn't get an HTTPS certificate for $TS_NAME. Turn on HTTPS certificates in your tailnet's DNS settings, then run the same command again."
}

# A timer that renews the certificate twice a day. tailscale cert
# gets a new one only when it's close to running out.
write_cert_units() {
  cat > "$CERT_UNIT.service.new" <<UNIT
[Unit]
Description=Pyo Sandbox tailnet certificate
After=tailscaled.service
Wants=tailscaled.service

[Service]
Type=oneshot
UMask=0077
ExecStart=/usr/bin/env tailscale cert --cert-file $ETC/tailnet/cert.pem --key-file $ETC/tailnet/key.pem $TS_NAME
UNIT
  cat > "$CERT_UNIT.timer.new" <<UNIT
[Unit]
Description=Renews the Pyo Sandbox tailnet certificate

[Timer]
OnBootSec=5min
OnUnitActiveSec=12h
RandomizedDelaySec=30min
Persistent=true

[Install]
WantedBy=timers.target
UNIT
  mv -f "$CERT_UNIT.service.new" "$CERT_UNIT.service"
  mv -f "$CERT_UNIT.timer.new" "$CERT_UNIT.timer"
  systemctl daemon-reload
  systemctl enable --now pyo-sandbox-cert.timer >/dev/null 2>&1 || true
}

# A server that moves off the tailnet: no certificate, and no timer for
# it. Tailscale itself stays.
remove_cert_units() {
  [ -e "$CERT_UNIT.timer" ] || [ -e "$CERT_UNIT.service" ] || [ -d "$ETC/tailnet" ] || return 0
  systemctl disable --now pyo-sandbox-cert.timer >/dev/null 2>&1 || true
  rm -f "$CERT_UNIT.service" "$CERT_UNIT.timer"
  rm -rf "$ETC/tailnet"
  systemctl daemon-reload || true
}

# The daemon joins Pyo over HTTPS. The code and the command key
# go to it in a root-only file, never in its arguments. It makes its own
# key, trades the code for its config and writes it, and waits while the
# tailnet doesn't list this server yet. Its last line says why when it
# fails. Without Tailscale there's no address or names to send.
join_file() {
  local relay=false
  ! no_tailscale || relay=true
  printf '{"pyoUrl": "%s", "serverId": "%s", "code": "%s", "commandKeys": "%s", "address": "%s", "hostname": "%s", "tailnetName": "%s", "relay": %s, "jailUid": %s, "jailGid": %s, "capability": ' \
    "$PYO_URL" "$SERVER" "$CODE" "$COMMAND_KEY" "$TS_IP" "$TS_HOST" "$TS_NAME" "$relay" "$JAIL_UID" "$JAIL_GID"
  cat "$WORK/capability.json"
  printf '}\n'
}
join_outbound() {
  local f=$ETC/join.json log=$WORK/join.log pid rc=0 why
  install -d -m 755 "$ETC"
  (umask 077 && join_file > "$f.new") && mv -f "$f.new" "$f"
  progress_start "Joining Pyo as $NAME…"
  RUST_LOG=off "$BIN" join --config "$ETC/config.json" --join "$f" >"$log" 2>&1 </dev/null &
  pid=$!
  while kill -0 "$pid" 2>/dev/null; do
    sleep 1
    progress_tick
  done
  wait "$pid" || rc=$?
  rm -f "$f"
  local again="This server couldn't join Pyo. Copy a fresh command from Pyo and run it again."
  if [ "$rc" != 0 ]; then
    why=$(grep -v '^[[:space:]]*$' "$log" | tail -n1 | sed 's/^Error: //')
    [ -n "$why" ] || why=$again
    fail "$why"
  fi
  joined || fail "$again"
  progress_end
}

# The user the jailer drops each VM to.
make_user() {
  id -u pyo-sandbox >/dev/null 2>&1 ||
    useradd --system --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin pyo-sandbox
  JAIL_UID=$(id -u pyo-sandbox)
  JAIL_GID=$(id -g pyo-sandbox)
}

# Into place by rename, so a running daemon keeps its binary until it
# restarts.
install_files() {
  local f
  install -d -m 755 "$LIB" "$ETC" "$DATA"
  for f in pyo-envd firecracker jailer; do
    install -m 755 "$WORK/bundle/$f" "$LIB/.$f.new" && mv -f "$LIB/.$f.new" "$LIB/$f"
  done
  install -m 644 "$WORK/bundle/vmlinux" "$LIB/.vmlinux.new" && mv -f "$LIB/.vmlinux.new" "$LIB/vmlinux"
  install -m 755 "$WORK/bundle/pyo-sandbox" "$BIN.new" && mv -f "$BIN.new" "$BIN"
}

# A config for the detection alone: no keys, nothing listens.
detect_config() {
  cat <<CFG
{"serverId": "detect", "listen": "127.0.0.1:$OLD_PORT", "root": "$DATA",
 "firecracker": "$LIB/firecracker", "jailer": "$LIB/jailer", "kernel": "$LIB/vmlinux",
 "envd": "$LIB/pyo-envd", "runsc": "$LIB/runsc", "keys": [], "jailUid": $JAIL_UID, "jailGid": $JAIL_GID}
CFG
}

# A field of the detection's JSON report.
report_field() { sed -n "s/^ *\"$1\": *\"\{0,1\}\([^\",]*\)\"\{0,1\},\{0,1\}$/\1/p" "$2" | head -n1; }

# The daemon's detection, its JSON report into capability.json.
detect_run() { "$BIN" detect --config "$WORK/detect.json" > "$WORK/capability.json"; }

# The detection once, its fields into RUNTIME, KVM, BOOT and REASON.
detect_once() {
  detect_config > "$WORK/detect.json"
  quietly "Checking what this server can run…" detect_run ||
    fail "Couldn't check what this server can run. Run the same command again."
  RUNTIME=$(report_field runtime "$WORK/capability.json")
  KVM=$(report_field kvm "$WORK/capability.json")
  BOOT=$(report_field bootMs "$WORK/capability.json")
  REASON=$(report_field reason "$WORK/capability.json")
}

# What this server can run. Without Firecracker it gets gVisor and is
# checked again. Stops here, before the code is used, when it can run
# neither. The detection's own output shows only when it fails.
detect() {
  detect_once
  if [ "$RUNTIME" != firecracker ] && [ ! -x "$LIB/runsc" ]; then
    add_gvisor
    detect_once
  fi
  case "$RUNTIME:$KVM" in
    firecracker:native) dot_line green "Firecracker on KVM. A test VM booted in ${BOOT:-?} ms." ;;
    firecracker:*) dot_line yellow "Firecracker on nested KVM. A test VM booted in ${BOOT:-?} ms, so sandboxes start slower." ;;
    gvisor:*) dot_line yellow "gVisor, because this server has no usable KVM." ;;
    *) fail "This server can't run sandboxes. ${REASON:-It has neither KVM nor gVisor.}" ;;
  esac
}

# This server's own settings for the daemon: the sandboxes' network and,
# with an edge domain, the edge proxy. Its HTTPS listener serves once the
# certificate and key are there.
local_config() {
  local cert=${EDGE_CERT:-$ETC/edge/cert.pem} key=${EDGE_KEY:-$ETC/edge/key.pem}
  printf '{\n  "network": {"pool": "198.18.0.0/16", "dns": ["1.1.1.1", "8.8.8.8"], "blocked": []}'
  if [ -n "$EDGE_DOMAIN" ]; then
    printf ',\n  "edge": {"domain": "%s", "https": "0.0.0.0:%s", "http": "0.0.0.0:%s", "cert": "%s", "key": "%s"}' \
      "$EDGE_DOMAIN" "$EDGE_HTTPS" "$EDGE_HTTP" "$cert" "$key"
  fi
  printf '\n}\n'
}

# Written on the first run and whenever --edge-domain is given. Otherwise
# kept, with whatever was changed in it by hand.
write_local_config() {
  local f=$ETC/local.json cert=${EDGE_CERT:-$ETC/edge/cert.pem} key=${EDGE_KEY:-$ETC/edge/key.pem}
  if [ -s "$f" ] && [ -z "$EDGE_DOMAIN" ]; then
    return 0
  fi
  local_config > "$f.new" && chmod 644 "$f.new" && mv -f "$f.new" "$f"
  [ -n "$EDGE_DOMAIN" ] || return 0
  if [ -s "$cert" ] && [ -s "$key" ]; then
    echo "Sandbox ports are served at https://<port>-<sandbox>.$EDGE_DOMAIN."
  else
    echo "Sandbox ports are served at http://<port>-<sandbox>.$EDGE_DOMAIN until there's a certificate."
    echo "Get one in Pyo if Cloudflare has the domain. Or put a certificate for *.$EDGE_DOMAIN at $cert and its key at $key."
  fi
}

# Whether the daemon's settings turn the edge proxy on.
edge_on() { grep -q '"edge"' "$ETC/local.json" 2>/dev/null; }

# The daemon's unit. KillMode=process: stopping or updating the daemon stops
# only the daemon, and the sandboxes (VMs it started) keep running. The new
# daemon adopts them.
write_unit() {
  local after="network-online.target tailscaled.service"
  ! no_tailscale || after=network-online.target
  cat > "$UNIT.new" <<UNIT
[Unit]
Description=Pyo Sandbox daemon
Documentation=https://pyo.dev/docs
After=$after
Wants=$after

[Service]
ExecStart=$BIN serve --config $ETC/config.json
Restart=always
RestartSec=2
KillMode=process
LimitNOFILE=1048576
TasksMax=infinity
Environment=RUST_LOG=info

[Install]
WantedBy=multi-user.target
UNIT
  mv -f "$UNIT.new" "$UNIT"
}

# The daemon over the tailnet only (HTTPS, :7443), and the edge proxy (80
# and 443) to everyone when it's on. Only ufw is managed here. The plain
# HTTP port Pyo called before 0.52.0 closes. Without Tailscale nothing
# listens for the daemon's API, so its port closes too.
firewall() {
  if command -v ufw >/dev/null && ufw status | grep -q "Status: active"; then
    if no_tailscale; then
      ufw delete allow in on tailscale0 to any port "$TLS_PORT" proto tcp >/dev/null 2>&1 || true
    else
      ufw allow in on tailscale0 to any port "$TLS_PORT" proto tcp comment 'Pyo sandbox daemon over Tailscale' >/dev/null
    fi
    ufw delete allow in on tailscale0 to any port "$OLD_PORT" proto tcp >/dev/null 2>&1 || true
    if edge_on; then
      ufw allow "$EDGE_HTTP/tcp" comment 'Pyo sandbox edge' >/dev/null
      ufw allow "$EDGE_HTTPS/tcp" comment 'Pyo sandbox edge' >/dev/null
    fi
  elif edge_on; then
    echo "If a firewall is in front of this server, open TCP $EDGE_HTTP and $EDGE_HTTPS to it for sandbox ports."
  fi
}

# The daemon answers its health check over HTTPS on its tailnet name.
# Without Tailscale nothing here can ask it, so it's up once Pyo took a
# report from the daemon running now: it notes that in $DATA/reported.
daemon_up() {
  if no_tailscale; then
    local pid
    pid=$(systemctl show -p MainPID --value pyo-sandbox 2>/dev/null || true)
    [ -n "$pid" ] && [ "$pid" != 0 ] && [ "$(cat "$DATA/reported" 2>/dev/null)" = "$pid" ]
    return
  fi
  curl -fsS -m 2 --resolve "$TS_NAME:$TLS_PORT:$TS_IP" "https://$TS_NAME:$TLS_PORT/v1/health" >/dev/null 2>&1
}

# Its log shows only when it doesn't start.
start_daemon() {
  systemctl daemon-reload
  systemctl enable pyo-sandbox >/dev/null 2>&1
  rm -f "$DATA/reported"
  systemctl restart pyo-sandbox
  wait_until -f "Starting the sandbox daemon…" 60 daemon_up && return 0
  journalctl -u pyo-sandbox -n 20 --no-pager >&2 || true
  if no_tailscale && systemctl is-active --quiet pyo-sandbox; then
    fail "The sandbox daemon started but can't reach Pyo. Its last log lines are above. Check this server's internet connection and run the same command again."
  fi
  fail "The sandbox daemon didn't start. Its last log lines are above. Run the same command again."
}

uninstall() {
  say "Removing the Pyo sandbox daemon"
  systemctl disable --now pyo-sandbox pyo-sandbox-cert.timer >/dev/null 2>&1 || true
  # Its sandboxes: the VMs it started outlive it by design.
  local p c m
  for p in $(pgrep -x firecracker || true); do
    case "$(readlink "/proc/$p/cwd" 2>/dev/null)" in "$DATA"/*) kill -9 "$p" 2>/dev/null || true ;; esac
  done
  # gVisor's sandboxes, their disks and network namespaces.
  if [ -x "$LIB/runsc" ]; then
    for c in $("$LIB/runsc" --root="$DATA/runsc" list --quiet 2>/dev/null || true); do
      "$LIB/runsc" --root="$DATA/runsc" delete --force "$c" >/dev/null 2>&1 || true
    done
  fi
  for m in $(awk -v d="$DATA/" 'index($5, d) == 1 { print $5 }' /proc/self/mountinfo | sort -r); do
    umount "$m" 2>/dev/null || umount -l "$m" 2>/dev/null || true
  done
  for c in $(ip netns list 2>/dev/null | awk '/^pyosbx[0-9]+/ { print $1 }'); do
    ip netns del "$c" 2>/dev/null || true
  done
  # Its firewall rules: the nftables table, and the iptables rules it adds
  # when another firewall drops forwarded traffic (they carry its comment).
  nft delete table inet pyo_sandbox >/dev/null 2>&1 || true
  if command -v iptables >/dev/null; then
    local c r
    for c in FORWARD DOCKER-USER; do
      iptables -w -S "$c" 2>/dev/null | grep -e '--comment pyo-sandbox ' | sed 's/^-A /-D /' |
        while read -r r; do
          # shellcheck disable=SC2086 # one rule's arguments
          iptables -w $r || true
        done
    done
  fi
  rm -f "$UNIT" "$BIN" "$CERT_UNIT.service" "$CERT_UNIT.timer"
  systemctl daemon-reload || true
  rm -rf "$LIB" "$ETC" "$DATA"
  if command -v ufw >/dev/null && ufw status | grep -q "Status: active"; then
    ufw delete allow in on tailscale0 to any port "$OLD_PORT" proto tcp >/dev/null 2>&1 || true
    ufw delete allow in on tailscale0 to any port "$TLS_PORT" proto tcp >/dev/null 2>&1 || true
    # Only the edge rules this script added: they carry its comment.
    if ufw status | grep -q "Pyo sandbox edge"; then
      ufw delete allow "$EDGE_HTTP/tcp" >/dev/null 2>&1 || true
      ufw delete allow "$EDGE_HTTPS/tcp" >/dev/null 2>&1 || true
    fi
  fi
  ok_line "Removed the Pyo sandbox daemon"
  if command -v tailscale >/dev/null && [ -n "$(tailscale ip -4 2>/dev/null)" ]; then
    echo "This machine is still on your tailnet. You can remove it in the Tailscale admin console."
  fi
}

cleanup() { [ -z "${WORK:-}" ] || rm -rf "$WORK"; }

main() {
  # Again here: after sudo, only the functions and SETTINGS came along.
  set -euo pipefail
  defaults
  parse_args "$@"
  become_root "$@"
  if [ -n "$UNINSTALL" ]; then
    uninstall
    return 0
  fi
  # A server from before 0.52.0 joins again with its Update command.
  outbound || needs_update
  check_system
  WORK=$(mktemp -d)
  trap cleanup EXIT
  fetch_bundle
  if ! no_tailscale; then
    join_tailnet
    tailnet_cert
  fi
  make_user
  install_files
  # A gVisor server's runsc follows the release too.
  [ ! -x "$LIB/runsc" ] || add_gvisor
  detect
  if [ -n "$CODE" ]; then
    join_outbound
  else
    say "Joined before: updating the daemon"
  fi
  write_local_config
  write_unit
  if no_tailscale; then
    remove_cert_units
  else
    write_cert_units
  fi
  firewall
  start_daemon
  if [ -n "$CODE" ]; then
    ok_line "$NAME is a sandbox server now. It shows up in Pyo in a few seconds."
  else
    ok_line "The sandbox daemon is updated. Its sandboxes kept running."
  fi
  ! no_tailscale || echo "The terminal and files open in Pyo."
}

# >>> pyo:release (the same in connect.sh, join.sh and deploy/sandbox.sh)
# With --version naming another Pyo release, runs that release's own
# script from pyo.dev, which keeps each release's scripts at
# https://pyo.dev/v/<version>/. Pyo 0.4.2 and earlier give pyo.dev's latest
# script their --version. The release workflow writes the release a script
# belongs to on the line marked pyo:release-version, in the copy it
# publishes. Pyo's own copy (<pyo>/install/) leaves it empty and never runs
# another.
run_release() {
  local name=$1 want="" prev="" arg dir rc=0
  local release="" # pyo:release-version
  shift
  for arg in "$@"; do
    [ "$prev" != --version ] || want=${arg#v}
    prev=$arg
  done
  [ -n "$release" ] && [ -n "$want" ] && [ "$want" != "$release" ] || return 0
  if [[ ! $want =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo "--version takes a Pyo release, like $release. \"$want\" isn't one." >&2
    exit 2
  fi
  dir=$(mktemp -d)
  if ! curl -fsSL --proto '=https' --retry 3 -o "$dir/$name" "https://pyo.dev/v/$want/$name"; then
    rm -rf "$dir"
    echo "pyo.dev has no $name for Pyo $want. Copy the command from your Pyo again." >&2
    exit 1
  fi
  # Piped into bash, the rest of this script is still in the pipe. Read it
  # out, so curl can finish and the other script doesn't take it as input.
  [ -f "${BASH_SOURCE[1]:-}" ] || [ -t 0 ] || cat >/dev/null
  bash "$dir/$name" "$@" || rc=$?
  rm -rf "$dir"
  exit "$rc"
}
# <<< pyo:release
run_release sandbox.sh "$@"
main "$@"
