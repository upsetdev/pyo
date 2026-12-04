#!/usr/bin/env bash
# Joins this machine to a Pyo cluster as a server (k3s agent).
# Pyo's "Add server" gives you the full command, e.g.:
#
#   curl -fsSL https://your-pyo/install/join.sh | bash -s -- \
#     --server pyo.tail1234.ts.net --token abc123.0123456789abcdef --name sg-1 \
#     --k3s v1.36.5+k3s1 [--tailscale-key tskey-auth-...] \
#     [--registry pyo.tail1234.ts.net:5005 --registry-token 9b1c...]
#
#   --server         the control plane's tailnet name or IP
#   --token          a join token (expires an hour after Pyo made it)
#   --name           this server's name in the cluster and on the tailnet
#   --k3s            the cluster's k3s version, installed here too
#   --tailscale-key  joins the tailnet when the machine isn't on it yet
#   --builder        a build-only server: only Pyo's builder runs on it
#   --registry       Pyo's registry door, for images Pyo builds
#   --registry-token the cluster's login there (pull only)
#   --version        runs this Pyo release's join.sh instead, from pyo.dev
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
run_release join.sh "$@"
# >>> pyo:become-root (the same in connect.sh and join.sh)
# Root, through sudo when it isn't: the script runs again as root, with
# the same arguments and Tailscale key. Run from a file, sudo runs that
# file. Piped into bash (curl ... | bash), the new shell reads the rest of
# the script from the same pipe, where bash left it: just after the line
# that calls this. So it's called before anything else runs, and before
# `set -euo pipefail`, which the rest sets again.
become_root() {
  [ "$(id -u)" = 0 ] && return 0
  if ! command -v sudo >/dev/null; then
    echo "Pyo needs root, and there's no sudo here. Run this as root." >&2
    exit 1
  fi
  local self=${BASH_SOURCE[1]:-}
  echo "Pyo needs root. Asking sudo..." >&2
  if [ -n "$self" ] && [ -f "$self" ]; then
    exec sudo env TS_AUTHKEY="${TS_AUTHKEY:-}" bash "$self" "$@"
  elif [ ! -t 0 ]; then
    exec sudo env TS_AUTHKEY="${TS_AUTHKEY:-}" bash -s -- "$@"
  fi
  echo "Run this as root (sudo)." >&2
  exit 1
}
# <<< pyo:become-root
# Before anything else is defined: piped in, the root shell reads on
# from here, without what came before.
become_root "$@"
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
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive

SERVER_IP="" K3S_TOKEN="" NODE_NAME="" K3S_VERSION="" TS_AUTHKEY="${TS_AUTHKEY:-}" BUILDER="" REGISTRY="" REGISTRY_TOKEN=""
while [ $# -gt 0 ]; do
  case "$1" in
    --server) SERVER_IP="$2"; shift 2 ;;
    --token) K3S_TOKEN="$2"; shift 2 ;;
    --name) NODE_NAME="$2"; shift 2 ;;
    --k3s) K3S_VERSION="$2"; shift 2 ;;
    --tailscale-key) TS_AUTHKEY="$2"; shift 2 ;;
    --builder) BUILDER=1; shift ;;
    --registry) REGISTRY="$2"; shift 2 ;;
    --registry-token) REGISTRY_TOKEN="$2"; shift 2 ;;
    # run_release (above) handled it.
    --version) shift 2 || shift ;;
    *) echo "Unknown option: $1" >&2; exit 2 ;;
  esac
done
[ -n "$SERVER_IP" ] && [ -n "$K3S_TOKEN" ] && [ -n "$NODE_NAME" ] && [ -n "$K3S_VERSION" ] || { echo "Usage: join.sh --server HOST --token TOKEN --name NAME --k3s VERSION [--tailscale-key KEY]" >&2; exit 2; }
[[ $K3S_VERSION =~ ^v[0-9]+\.[0-9]+\.[0-9]+\+k3s[0-9]+$ ]] || { echo "--k3s takes the cluster's k3s version, like v1.37.2+k3s1; this is $K3S_VERSION." >&2; exit 2; }
[ "$(id -u)" = 0 ] || { echo "Run it as root (sudo)." >&2; exit 1; }
[ "$(uname -s)" = Linux ] || { echo "Pyo servers run Linux, and this is $(uname -s)." >&2; exit 1; }
case "$(uname -m)" in
  x86_64 | amd64) ;;
  *) echo "Pyo's images are built for x86-64 (amd64), and this machine is $(uname -m)." >&2; exit 1 ;;
esac
command -v curl >/dev/null || { echo "curl is missing. Install it and run this again." >&2; exit 1; }

# >>> pyo:sandbox-server (the same in deploy/install.sh, connect.sh and join.sh)
# A sandbox server (deploy/sandbox.sh: its config, or its unit) runs nothing
# else, so k3s isn't put beside it: one machine is one kind of server. Run
# before anything changes. sandbox.sh --uninstall takes both away.
refuse_sandbox_server() {
  local f
  for f in "${SANDBOX_CONFIG:-/etc/pyo-sandbox/config.json}" "${SANDBOX_UNIT:-/etc/systemd/system/pyo-sandbox.service}"; do
    if [ -e "$f" ]; then
      echo "This machine is a sandbox server. Sandbox servers run nothing else: use another machine, or take it off first with sandbox.sh --uninstall." >&2
      exit 1
    fi
  done
}
# <<< pyo:sandbox-server
refuse_sandbox_server

# >>> pyo:k3s-pin (deploy/k3s.env)
PYO_K3S_VERSION=v1.37.2+k3s1
PYO_K3S_INSTALLER_SHA256=ed01f89fd977bf20ac1516bbebf8370bf3ddbaa55dac8aba610956a4c78cc00b
PYO_K3S_SHA256_AMD64=265b3ee6a3198ef14033c63ef46cbb32370d83795199fb6d1b01f21575eddbda
PYO_K3S_SHA256_ARM64=a779ccf1e5e2e33a62f5a29c2f1c0bbf99431e100579d4c10f0aa0742a6aa84b
# <<< pyo:k3s-pin

# >>> pyo:k3s (the same in deploy/install.sh, connect.sh, join.sh, scripts/setup-host.sh and scripts/join-node.sh)
# k3s, checked before anything is installed: k3s's own installer at the
# tag of the pinned version (PYO_K3S_VERSION) against its SHA-256, and the
# binary against the pinned SHA-256 for this architecture, or, for another
# version (a cluster that runs one), against that GitHub release's checksum
# list. k3s_fetch DIR VERSION downloads and checks; k3s_install DIR ARGS...
# puts the binary in /usr/local/bin and runs the installer with ARGS
# (INSTALL_K3S_EXEC, K3S_URL and K3S_TOKEN pass through).
k3s_fail() {
  echo "Error: $*" >&2
  exit 1
}
# Four tries, as a download can fail on a bad connection. Not curl's
# --retry-all-errors, which older curl (RHEL 8, Ubuntu 20.04) lacks.
k3s_get() {
  local i
  for i in 1 2 3 4; do
    curl -fsSL --proto '=https' --max-time 600 -o "$2" "$1" && return 0
    [ "$i" = 4 ] || sleep 2
  done
  k3s_fail "Couldn't download $1."
}
k3s_sha_ok() { [ "$(sha256sum "$1" | cut -d' ' -f1)" = "$2" ]; }
k3s_fetch() {
  local dir=$1 version=$2 arch bin want rel
  case "$(uname -m)" in
    x86_64 | amd64) arch=amd64 bin=k3s want=${PYO_K3S_SHA256_AMD64:-} ;;
    aarch64 | arm64) arch=arm64 bin=k3s-arm64 want=${PYO_K3S_SHA256_ARM64:-} ;;
    *) k3s_fail "There's no k3s for $(uname -m)." ;;
  esac
  [[ ${PYO_K3S_VERSION:-} =~ ^v[0-9]+\.[0-9]+\.[0-9]+\+k3s[0-9]+$ ]] && [[ ${PYO_K3S_INSTALLER_SHA256:-} =~ ^[0-9a-f]{64}$ ]] ||
    k3s_fail "This script doesn't say which k3s to install."
  [[ $version =~ ^v[0-9]+\.[0-9]+\.[0-9]+\+k3s[0-9]+$ ]] || k3s_fail "\"$version\" isn't a k3s version, like $PYO_K3S_VERSION."
  rel="https://github.com/k3s-io/k3s/releases/download/${version//+/%2B}"
  mkdir -p "$dir"
  echo "Downloading k3s $version and checking it…"
  k3s_get "https://raw.githubusercontent.com/k3s-io/k3s/${PYO_K3S_VERSION//+/%2B}/install.sh" "$dir/install.sh"
  k3s_sha_ok "$dir/install.sh" "$PYO_K3S_INSTALLER_SHA256" ||
    k3s_fail "The downloaded k3s installer doesn't match the expected checksum, so it won't run."
  if [ "$version" != "$PYO_K3S_VERSION" ]; then
    k3s_get "$rel/sha256sum-$arch.txt" "$dir/sha256sum.txt"
    want=$(awk -v f="$bin" '$2 == f { print $1 }' "$dir/sha256sum.txt")
  fi
  [[ $want =~ ^[0-9a-f]{64}$ ]] || k3s_fail "There's no checksum for k3s $version ($bin)."
  k3s_get "$rel/$bin" "$dir/k3s"
  k3s_sha_ok "$dir/k3s" "$want" ||
    k3s_fail "The downloaded k3s binary doesn't match the expected checksum, so it won't be installed."
  chmod 755 "$dir/k3s"
}
k3s_install() {
  local dir=$1
  shift
  [ -x "$dir/k3s" ] && [ -f "$dir/install.sh" ] || k3s_fail "k3s wasn't downloaded."
  install -m 755 "$dir/k3s" /usr/local/bin/.k3s.new
  mv -f /usr/local/bin/.k3s.new /usr/local/bin/k3s
  INSTALL_K3S_SKIP_DOWNLOAD=binary INSTALL_K3S_BIN_DIR=/usr/local/bin sh "$dir/install.sh" "$@"
}
# <<< pyo:k3s
# A joined server runs k3s as k3s-agent.
K3S_UNIT=k3s-agent
# >>> pyo:small-machine (the same in deploy/install.sh, connect.sh, join.sh, scripts/setup-host.sh and scripts/join-node.sh)
# Run before k3s is installed, or on a k3s that's already installed with
# k3s_memory_refresh. What follows this machine's memory, worked out again
# at every boot by /usr/local/lib/pyo-memory.sh, so a machine given more
# or less memory gets the matching settings when it restarts.
# Under 3.5 GB of memory: k3s gets a soft memory limit, GOMEMLIMIT
# (gomemlimit in the helper), so its Go runtime collects garbage sooner
# instead of growing. Under 2.75 GB, also compressed swap in memory
# (zram, half the memory, pyo-zram.service) for what runs outside
# containers, k3s itself above all (containers don't swap), unless the
# machine has swap of its own. From 3.5 GB, neither. At any size, kubelet
# sets aside memory for k3s and the system (kube-reserved and
# system-reserved, in a k3s config drop-in), so the scheduler only hands
# containers what's left: 256 MiB under 1.5 GB, 512 MiB under 3.5 GB,
# 768 MiB under 8 GB, 1 GiB from there. The same drop-in holds when
# kubelet frees disk space (disk_settings in the helper).
# K3S_UNIT: k3s's systemd unit, k3s (a server) unless the script sets
# k3s-agent first (a server joined to a cluster).
K3S_UNIT=${K3S_UNIT:-k3s}
K3S_MEMORY_CONFIG=/etc/rancher/k3s/config.yaml.d/50-pyo-memory.yaml
K3S_MEMORY_CHANGED=""
small_machine() {
  local env before
  # What k3s runs with now: kubelet's reservations and its GOMEMLIMIT.
  before=$(cat "$K3S_MEMORY_CONFIG" /run/pyo-k3s.env 2>/dev/null || true)
  mkdir -p "/etc/systemd/system/$K3S_UNIT.service.d"
  cat > /usr/local/lib/pyo-memory.sh <<'MEMORY'
#!/bin/sh
# Managed by Pyo: k3s's GOMEMLIMIT, kubelet's settings and compressed
# swap (zram), from this machine's memory at every boot.
mem=$(awk '/^MemTotal:/ { print int($2 / 1024) }' "${PYO_MEMINFO:-/proc/meminfo}")
# k3s's soft memory limit in MiB: 40% of the memory, at least 768 MiB
# (k3s's own heap is 330 to 400 MB: a lower limit keeps its garbage
# collector running all the time).
gomemlimit() {
  limit=$((mem * 2 / 5))
  [ "$limit" -ge 768 ] || limit=768
  echo "$limit"
}
# What kubelet sets aside in MiB, for k3s (kube-reserved: its one process
# holds 500 to 600 MB on a small machine) and for the system
# (system-reserved: sshd, tailscaled, journald, …).
reserved() {
  if [ "$mem" -lt 1536 ]; then
    echo "192 64"
  elif [ "$mem" -lt 3584 ]; then
    echo "384 128"
  elif [ "$mem" -lt 8192 ]; then
    echo "512 256"
  else
    echo "768 256"
  fi
}
# When kubelet frees disk space, at any size. Under 5% free it deletes
# unused images, then evicts pods, and the server counts as short of disk
# (DiskPressure) until it has 1 GiB more than that. k3s's own 10% more
# kept a server whose disk was filled by something else short of disk
# for hours, evicting nearly every pod for space they didn't hold.
# Unused images go from 85% used down to 75%, well before any of that.
# eviction-hard replaces k3s's whole list, which has these two only: no
# memory or inode limits (the reservations above leave the memory room).
disk_settings() {
  printf '  - "%s"\n' 'eviction-hard=imagefs.available<5%,nodefs.available<5%' \
    'eviction-minimum-reclaim=imagefs.available=1Gi,nodefs.available=1Gi' \
    'image-gc-high-threshold=85' 'image-gc-low-threshold=75'
}
case "$1" in
  k3s-env)
    # For k3s's EnvironmentFile: GOMEMLIMIT under 3.5 GB, else nothing.
    if [ "${mem:-0}" -gt 0 ] && [ "$mem" -lt 3584 ]; then
      echo "GOMEMLIMIT=$(gomemlimit)MiB"
    fi
    ;;
  k3s-config)
    # k3s's config drop-in ($2): kubelet's reservations (none when the
    # memory can't be read) and its disk settings.
    [ -n "$2" ] || exit 2
    out=$2
    mkdir -p "$(dirname "$out")"
    {
      echo "# Managed by Pyo: kubelet's settings, from this machine's memory at each start."
      echo 'kubelet-arg+:'
      if [ "${mem:-0}" -gt 0 ]; then
        set -- $(reserved)
        printf '  - "%s"\n' "kube-reserved=memory=$1Mi" "system-reserved=memory=$2Mi"
      fi
      disk_settings
    } > "$out.new" && mv -f "$out.new" "$out"
    ;;
  zram-start)
    [ "${mem:-0}" -gt 0 ] && [ "$mem" -lt 2816 ] || exit 0
    [ -z "$(swapon --show=NAME --noheadings 2>/dev/null)" ] || exit 0
    command -v zramctl >/dev/null && modprobe zram 2>/dev/null || exit 0
    d=$(zramctl --find --size "$((mem / 2))MiB") && mkswap "$d" >/dev/null && swapon -p 100 "$d" && echo "$d" > /run/pyo-zram
    ;;
  zram-stop)
    [ -f /run/pyo-zram ] || exit 0
    d=$(cat /run/pyo-zram)
    swapoff "$d"
    for i in 1 2 3 4 5; do
      zramctl --reset "$d" 2>/dev/null && break
      sleep 1
    done
    rm -f /run/pyo-zram
    ;;
esac
MEMORY
  chmod 755 /usr/local/lib/pyo-memory.sh
  printf '%s\n' '# Managed by Pyo: GOMEMLIMIT on a small machine and what kubelet sets aside, worked out at each start.' '[Service]' \
    "ExecStartPre=-/bin/sh -c '/usr/local/lib/pyo-memory.sh k3s-env > /run/pyo-k3s.env'" \
    "ExecStartPre=-/usr/local/lib/pyo-memory.sh k3s-config $K3S_MEMORY_CONFIG" \
    'EnvironmentFile=-/run/pyo-k3s.env' > "/etc/systemd/system/$K3S_UNIT.service.d/pyo-memory.conf"
  printf '%s\n' '[Unit]' 'Description=Pyo: compressed swap in memory (zram) on a small machine' "Before=$K3S_UNIT.service" \
    '[Service]' 'Type=oneshot' 'RemainAfterExit=yes' \
    'ExecStart=/usr/local/lib/pyo-memory.sh zram-start' 'ExecStop=/usr/local/lib/pyo-memory.sh zram-stop' \
    '[Install]' 'WantedBy=multi-user.target' > /etc/systemd/system/pyo-zram.service
  systemctl daemon-reload
  systemctl enable --now pyo-zram.service >/dev/null 2>&1 || echo "Couldn't set up compressed swap. Going on without it." >&2
  env=$(/usr/local/lib/pyo-memory.sh k3s-env)
  /usr/local/lib/pyo-memory.sh k3s-config "$K3S_MEMORY_CONFIG" || true
  [ "$before" = "$(cat "$K3S_MEMORY_CONFIG" 2>/dev/null; [ -z "$env" ] || echo "$env")" ] || K3S_MEMORY_CHANGED=1
}
# The same on a k3s that's already installed ($K3S_UNIT.service). k3s uses what
# changed once it restarts: it restarts here, unless $1 is "later" (the
# caller restarts it, when K3S_MEMORY_CHANGED is set). Containers keep
# running while k3s restarts.
k3s_memory_refresh() {
  systemctl cat "$K3S_UNIT.service" >/dev/null 2>&1 || return 0
  K3S_MEMORY_CHANGED=""
  small_machine
  [ -n "$K3S_MEMORY_CHANGED" ] || return 0
  echo "k3s restarts briefly. Services keep running."
  [ "${1:-}" = later ] || systemctl restart "$K3S_UNIT"
}
# <<< pyo:small-machine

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
# >>> pyo:k3s-tailnet (the same in connect.sh, join.sh and deploy/install.sh)
# k3s over the tailnet: the node's address and flannel's interface are
# Tailscale's, in their own drop-in. With names, the Kubernetes API's
# certificate names them too. Succeeds when it wrote something new.
K3S_TAILNET_CONFIG=${K3S_TAILNET_CONFIG:-/etc/rancher/k3s/config.yaml.d/40-pyo-tailnet.yaml}
# tailscaled's drop-in, written each time: a tailscaled restart (an
# update) makes tailscale0 anew, and flannel, which runs over it, loses
# its routes to the other servers until k3s restarts. So k3s restarts
# after tailscaled starts, when k3s runs. tailscaled keeps /run/tailscale
# while it restarts, so the tailnet pods' mount of it keeps the socket.
TAILSCALED_DROP_IN=${TAILSCALED_DROP_IN:-/etc/systemd/system/tailscaled.service.d/pyo-k3s.conf}
k3s_tailnet_config() { # IP [NAME...]
  local ip=$1 new n unit
  shift
  unit=$(printf '%s\n' '# Managed by Pyo: k3s restarts with tailscaled, which keeps its socket folder.' '[Service]' \
    'RuntimeDirectoryPreserve=yes' \
    "ExecStartPost=-/bin/sh -c 'systemctl try-restart --no-block k3s.service k3s-agent.service'")
  if [ "$(cat "$TAILSCALED_DROP_IN" 2>/dev/null)" != "$unit" ]; then
    mkdir -p "$(dirname "$TAILSCALED_DROP_IN")"
    printf '%s\n' "$unit" > "$TAILSCALED_DROP_IN"
    ${SYSTEMCTL:-systemctl} daemon-reload 2>/dev/null || true
  fi
  new=$(
    printf 'node-ip: "%s"\nflannel-iface: tailscale0\n' "$ip"
    if [ $# -gt 0 ]; then
      echo "tls-san+:"
      for n in "$@"; do printf '  - "%s"\n' "$n"; done
    fi
  )
  [ -f "$K3S_TAILNET_CONFIG" ] && [ "$(cat "$K3S_TAILNET_CONFIG")" = "$new" ] && return 1
  mkdir -p "$(dirname "$K3S_TAILNET_CONFIG")"
  printf '%s\n' "$new" > "$K3S_TAILNET_CONFIG"
}
# <<< pyo:k3s-tailnet

# Tailscale: the cluster talks over your tailnet.
command -v tailscale >/dev/null || quietly "Installing Tailscale…" tailscale_install || exit 1
systemctl enable --now tailscaled
if [ -z "$(tailscale ip -4 2>/dev/null)" ]; then
  [ -n "$TS_AUTHKEY" ] || { echo "Not on the tailnet yet: copy the full command from Pyo." >&2; exit 1; }
  quietly "Joining your tailnet…" tailscale up --authkey "$TS_AUTHKEY" --hostname "$NODE_NAME" --timeout 120s || true
fi
tailnet_lock_wait
TS_IP=$(tailscale ip -4 2>/dev/null | head -n1 || true)
[ -n "$TS_IP" ] || { echo "This machine didn't join the tailnet (see above)." >&2; exit 1; }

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

# The control plane and Pyo's registry door by tailnet name, now that this
# machine is on the tailnet: k3s and containerd keep their IPs.
SERVER_IP=$(tailnet_host "$SERVER_IP")
[ -z "$REGISTRY" ] || REGISTRY=$(tailnet_hostport "$REGISTRY")

# Firewall: cluster traffic over the tailnet, web traffic from anywhere.
if command -v ufw >/dev/null && ufw status | grep -q "Status: active"; then
  ufw allow in on tailscale0 comment 'k3s over Tailscale' >/dev/null
  ufw allow 80/tcp comment 'Pyo ingress' >/dev/null
  ufw allow 443/tcp comment 'Pyo ingress' >/dev/null
fi

# k3s agent, matching the cluster's version; Pyo-built images come from
# the control plane's registry.
# NVIDIA GPU: containers use it through the NVIDIA Container Toolkit, which
# k3s looks for when it starts (and then has an "nvidia" runtime). The
# driver is never installed here: that's yours to install (and reboot for).
# The toolkit is installed from NVIDIA's repository on apt and dnf/yum
# systems; elsewhere this says what's missing. Sets GPU_LABELS when the GPU
# is ready for containers, and GPU_TOOLKIT_NEW when the toolkit was just
# installed (a k3s that's already running has to restart to see it). A GPU
# that can't be used yet is labelled pyo/gpu=no-driver or no-toolkit, so
# Pyo can say what's missing.
GPU_LABELS="" GPU_TOOLKIT_NEW=""
nvidia_gpu() {
  local d found="" model mem pm
  for d in /sys/bus/pci/devices/*; do
    [ "$(cat "$d/vendor" 2>/dev/null)" = 0x10de ] || continue
    case "$(cat "$d/class" 2>/dev/null)" in 0x0300*|0x0302*) found=1 ;; esac
  done
  [ -n "$found" ] || return 0
  if ! nvidia-smi -L >/dev/null 2>&1; then
    echo "This machine has an NVIDIA GPU, but no working driver (nvidia-smi fails), so Pyo won't use it." >&2
    echo "  Install the driver, reboot, and run this again. On Ubuntu: sudo ubuntu-drivers install" >&2
    echo "  Elsewhere: https://docs.nvidia.com/datacenter/tesla/driver-installation-guide/" >&2
    echo "  Carrying on without the GPU." >&2
    GPU_LABELS="pyo/gpu=no-driver"
    return 0
  fi
  if ! command -v nvidia-container-runtime >/dev/null; then
    echo "Setting up the GPU for containers…"
    if command -v apt-get >/dev/null; then
      if signing_key https://nvidia.github.io/libnvidia-container/gpgkey "$NVIDIA_KEY" /usr/share/keyrings/nvidia-container-toolkit-keyring.gpg; then
        # shellcheck disable=SC2016 # $(ARCH) is apt's
        echo 'deb [signed-by=/usr/share/keyrings/nvidia-container-toolkit-keyring.gpg] https://nvidia.github.io/libnvidia-container/stable/deb/$(ARCH) /' \
          > /etc/apt/sources.list.d/nvidia-container-toolkit.list
        apt-get update -qq && apt-get install -y -qq nvidia-container-toolkit >/dev/null
      fi
    elif pm=$(command -v dnf || command -v yum); then
      if signing_key https://nvidia.github.io/libnvidia-container/gpgkey "$NVIDIA_KEY" /etc/pki/rpm-gpg/RPM-GPG-KEY-nvidia-container-toolkit armor; then
        cat > /etc/yum.repos.d/nvidia-container-toolkit.repo <<'REPO'
[nvidia-container-toolkit]
name=nvidia-container-toolkit
baseurl=https://nvidia.github.io/libnvidia-container/stable/rpm/$basearch
repo_gpgcheck=1
gpgcheck=0
enabled=1
gpgkey=file:///etc/pki/rpm-gpg/RPM-GPG-KEY-nvidia-container-toolkit
REPO
        "$pm" install -y -q nvidia-container-toolkit
      fi
    else
      echo "Pyo can't install the NVIDIA Container Toolkit on this system. Install it" >&2
      echo "  (https://docs.nvidia.com/datacenter/cloud-native/container-toolkit/latest/install-guide.html)" >&2
      echo "  and run this again. Carrying on without the GPU." >&2
      GPU_LABELS="pyo/gpu=no-toolkit"
      return 0
    fi
    command -v nvidia-container-runtime >/dev/null || { echo "The NVIDIA Container Toolkit didn't install. Carrying on without the GPU." >&2; GPU_LABELS="pyo/gpu=no-toolkit"; return 0; }
    # shellcheck disable=SC2034 # connect.sh uses it; here the k3s installer restarts k3s anyway
    GPU_TOOLKIT_NEW=1
  fi
  # The model as a label value: "NVIDIA GeForce RTX 4090" -> NVIDIA-GeForce-RTX-4090.
  model=$(nvidia-smi --query-gpu=name --format=csv,noheader 2>/dev/null | head -n1 | tr -c 'A-Za-z0-9._-' '-' | cut -c1-63 | sed 's/--*/-/g; s/^[-._]*//; s/[-._]*$//')
  mem=$(nvidia-smi --query-gpu=memory.total --format=csv,noheader,nounits 2>/dev/null | head -n1 | tr -dc 0-9)
  GPU_LABELS="pyo/gpu=nvidia${model:+ pyo/gpu-model=$model}${mem:+ pyo/gpu-memory-mib=$mem}"
  echo "The GPU is ready for containers."
}
nvidia_gpu

# The cluster's k3s, downloaded and checked before anything changes.
K3S_DIR=$(mktemp -d)
trap 'rm -rf "$K3S_DIR"' EXIT
quietly "Downloading k3s…" k3s_fetch "$K3S_DIR" "$K3S_VERSION" ||
  { echo "Couldn't download k3s. Check this machine's internet connection and run the same command again." >&2; exit 1; }

mkdir -p /etc/rancher/k3s
# >>> pyo:registries (the same in deploy/install.sh, connect.sh and join.sh)
# /etc/rancher/k3s/registries.yaml, the registry mirrors and logins k3s
# reads when it starts. Pyo keeps its own entries in it and leaves the
# others as they are:
# - mirrors "127.0.0.1:5005": the images Pyo builds, from the registry on
#   this machine or through Pyo's registry door, with the cluster's login
#   under configs (user pyo-cluster).
# - mirrors "ghcr.io": Pyo's own images (ghcr.io/upsetdev/pyo and
#   ghcr.io/upsetdev/pyo-*) from Docker Hub's copy (docker.io/upsetdev/...)
#   when ghcr.io doesn't answer. Both copies have the same digests and Pyo
#   pulls by digest, so either gives the same image. The rewrite keeps
#   every other ghcr.io image off Docker Hub: its name is written twice
#   ("alice/app" is asked for as "alice/appalice/app"), which no Docker Hub
#   repository is, and k3s's last try is ghcr.io itself, with its real name.
#   Someone else's entry for ghcr.io stays as it is, without the fallback.
# registries_merge [--local | --door ADDRESS TOKEN]: the file with Pyo's
# entries. --local: the registry on this machine, unless there's an entry
# for 127.0.0.1:5005 already. --door: Pyo's registry door at ADDRESS, with
# the cluster's login TOKEN. Sets REGISTRIES_CHANGED when this call
# changed the file. On a file it can't read (another layout than k3s's docs show),
# changes nothing, says what to add, and fails.
REGISTRIES_FILE=${REGISTRIES_FILE:-/etc/rancher/k3s/registries.yaml}
REGISTRIES_CHANGED=""
# registries_yaml MODE ADDRESS TOKEN: stdin's file with Pyo's entries.
# Exits 3 on a file it can't read ("line N" on stderr), and says "own-ghcr"
# on stderr when the file's ghcr.io entry isn't Pyo's.
registries_yaml() {
  awk -v mode="$1" -v door="$2" -v token="$3" '
    function pyo_local() {
      return "  \"127.0.0.1:5005\":\n    endpoint:\n      - \"http://" (mode == "--door" ? door : "127.0.0.1:5005") "\"\n"
    }
    function pyo_door() {
      return "  \"" door "\":\n    auth:\n      username: pyo-cluster\n      password: \"" token "\"\n"
    }
    BEGIN {
      ghcr = "  \"ghcr.io\":\n    endpoint:\n      - \"https://ghcr.io:443\"\n      - \"https://registry-1.docker.io\"\n" \
        "    rewrite:\n      \"^(upsetdev/pyo(?:-[a-z0-9._-]+)?)$|^(.+)$\": \"${1}${2}${2}\"\n"
      sec = ""; n = 0; open = 0; bad = 0; head = ""
    }
    bad { next }
    /^[ ]*$/ { next }
    /^# Pyo:/ { next }
    /^[ ]*#/ { if (open) etext[n] = etext[n] $0 "\n"; else head = head $0 "\n"; next }
    /^(mirrors|configs):[ ]*(#.*)?$/ { sec = substr($0, 1, 7); open = 0; next }
    /^  [^ ]/ {
      if (sec == "") { bad = NR; next }
      k = substr($0, 3)
      q = substr(k, 1, 1)
      if (q == "\"" || q == "\047") {
        i = index(substr(k, 2), q)
        if (!i) { bad = NR; next }
        key = substr(k, 2, i - 1); rest = substr(k, i + 2)
      } else if (match(k, /:( |$)/)) {
        key = substr(k, 1, RSTART - 1); rest = substr(k, RSTART)
      } else { bad = NR; next }
      if (rest !~ /^:/) { bad = NR; next }
      n++; esec[n] = sec; ekey[n] = key; etext[n] = $0 "\n"; open = 1
      next
    }
    /^   / { if (!open) { bad = NR; next } etext[n] = etext[n] $0 "\n"; next }
    { bad = NR }
    END {
      if (bad) { print "line " bad > "/dev/stderr"; exit 3 }
      loc = 0; gh = 0; dr = 0
      for (i = 1; i <= n; i++) {
        if (esec[i] == "mirrors" && ekey[i] == "127.0.0.1:5005" && !loc) loc = i
        if (esec[i] == "mirrors" && ekey[i] == "ghcr.io" && !gh) gh = i
        if (mode == "--door" && esec[i] == "configs" && (ekey[i] == door || etext[i] ~ /\n      username: pyo-cluster\n/)) {
          if (!dr) dr = i; else drop[i] = 1
        }
      }
      if (gh && etext[gh] != ghcr) print "own-ghcr" > "/dev/stderr"
      printf "%s", head
      print "# Pyo: keeps its entries here (127.0.0.1:5005, ghcr.io and its registry"
      print "# Pyo: door'\''s login) and leaves the others as they are."
      print "mirrors:"
      for (i = 1; i <= n; i++) {
        if (esec[i] != "mirrors") continue
        if (i == loc && mode == "--door") printf "%s", pyo_local()
        else printf "%s", etext[i]
      }
      if (!loc && mode != "") printf "%s", pyo_local()
      if (!gh) printf "%s", ghcr
      c = ""
      for (i = 1; i <= n; i++) {
        if (esec[i] != "configs" || drop[i]) continue
        c = c (i == dr ? pyo_door() : etext[i])
      }
      if (mode == "--door" && !dr) c = c pyo_door()
      if (c != "") printf "configs:\n%s", c
    }
  '
}
registries_merge() {
  local mode=${1:-} door=${2:-} token=${3:-} file=$REGISTRIES_FILE new why
  REGISTRIES_CHANGED=""
  why=$(mktemp)
  if ! new=$({ cat "$file" 2>/dev/null || true; } | registries_yaml "$mode" "$door" "$token" 2>"$why"); then
    echo "Pyo can't read $file ($(cat "$why")), so it stays as it is. Add these entries to it, then run this again:" >&2
    registries_yaml "$mode" "$door" "<the --registry-token of Pyo's command>" </dev/null | grep -v '^# Pyo:' | sed 's/^/  /' >&2
    rm -f "$why"
    return 1
  fi
  if grep -q own-ghcr "$why"; then
    echo "$file has its own entry for ghcr.io, which stays. Pyo's images won't come from Docker Hub here when ghcr.io is down." >&2
  fi
  rm -f "$why"
  if [ "$new" != "$(cat "$file" 2>/dev/null)" ]; then
    mkdir -p "$(dirname "$file")"
    (umask 077 && printf '%s\n' "$new" > "$file.new") && mv -f "$file.new" "$file"
    REGISTRIES_CHANGED=1
  fi
  chmod 600 "$file"
}
# <<< pyo:registries
# Images Pyo builds, through its registry door with the cluster's login,
# and the fallback for Pyo's own images.
if [ -n "$REGISTRY" ] && [ -n "$REGISTRY_TOKEN" ]; then
  registries_merge --door "$REGISTRY" "$REGISTRY_TOKEN" || exit 1
else
  registries_merge || true
fi
k3s_tailnet_config "$TS_IP" || true
cat > /etc/rancher/k3s/config.yaml <<CFG
node-name: "$NODE_NAME"
node-label:
  - "pyo/via=tailscale"
CFG
for l in $GPU_LABELS; do echo "  - \"$l\"" >> /etc/rancher/k3s/config.yaml; done
# A build-only server: labelled, and tainted so nothing but the builder
# (which tolerates it) is scheduled here.
if [ -n "$BUILDER" ]; then
  cat >> /etc/rancher/k3s/config.yaml <<CFG
  - "pyo/builder=true"
node-taint:
  - "pyo/builder=true:NoSchedule"
CFG
fi
# AppArmor: Ubuntu with kernel 6.17+ and
# kernel.apparmor_restrict_unprivileged_unconfined=1 stacks container
# profiles, and containerd's default one then stops processes in a container
# signalling each other (Postgres, Go programs and CoreDNS hang). Install a
# corrected copy before k3s starts, unless someone else's profile is there.
# https://github.com/containerd/containerd/issues/14485
# The profile below is crates/pyo-api/assets/cri-containerd.apparmor.d.
apparmor_workaround() {
  command -v apparmor_parser >/dev/null || return 0
  [ "$(cat /proc/sys/kernel/apparmor_restrict_unprivileged_unconfined 2>/dev/null)" = 1 ] || return 0
  local kv maj min f=/etc/apparmor.d/cri-containerd.apparmor.d
  kv=$(uname -r); maj=${kv%%.*}; min=${kv#*.}; min=${min%%.*}
  [ "$maj" -gt 6 ] || { [ "$maj" -eq 6 ] && [ "$min" -ge 17 ]; } || return 0
  if [ -f "$f" ] && ! head -n1 "$f" | grep -q '^# Managed by Pyo'; then
    return 0
  fi
  cat > "$f" <<'PYO_APPARMOR_PROFILE'
# Managed by Pyo. Remove this file and restart k3s once k3s ships a
# containerd with the fix below.
#
# containerd's default container profile (contrib/apparmor/template.go in
# containerd v2.3.4, as bundled with k3s v1.36.5), with two lines added.
# On Ubuntu with kernel.apparmor_restrict_unprivileged_unconfined=1 and
# kernel 6.17+/7.0, container processes run under the stacked label
# "cri-containerd.apparmor.d//&unconfined", which the stock
# "peer=cri-containerd.apparmor.d" rules don't match: processes in the same
# container can't signal each other (Postgres, Go programs, CoreDNS hang).
# https://github.com/containerd/containerd/issues/14485
# https://github.com/k3s-io/k3s/issues/13625
#
# AppArmor loads this at boot, before k3s; containerd then keeps the
# loaded profile instead of generating its own.

abi <abi/3.0>,

#include <tunables/global>

profile cri-containerd.apparmor.d flags=(attach_disconnected,mediate_deleted) {
  #include <abstractions/base>

  network,
  capability,
  file,
  umount,
  # Host (privileged) processes may send signals to container processes.
  signal (receive) peer=unconfined,
  # runc may send signals to container processes.
  signal (receive) peer=runc,
  # crun may send signals to container processes.
  signal (receive) peer=crun,
  # Manager may send signals to container processes.
  signal (receive) peer=unconfined,
  # Container processes may send signals amongst themselves.
  signal (send,receive) peer=cri-containerd.apparmor.d,
  # Pyo: the same, for the stacked label (the bug above).
  signal (send,receive) peer=cri-containerd.apparmor.d//&unconfined,

  deny @{PROC}/* w,   # deny write for all files directly in /proc (not in a subdir)
  # deny write to files not in /proc/<number>/** or /proc/sys/**
  deny @{PROC}/{[^1-9/],[^1-9/][^0-9/],[^1-9s/][^0-9y/][^0-9s/],[^1-9/][^0-9/][^0-9/][^0-9/]*}/** w,
  deny @{PROC}/sys/[^k]** w,  # deny /proc/sys except /proc/sys/k* (effectively /proc/sys/kernel)
  deny @{PROC}/sys/kernel/{?,??,[^s][^h][^m]**} w,  # deny everything except shm* in /proc/sys/kernel/
  deny @{PROC}/sysrq-trigger rwklx,
  deny @{PROC}/kcore rwklx,

  deny mount,

  deny /sys/[^f]*/** wklx,
  deny /sys/f[^s]*/** wklx,
  deny /sys/fs/[^c]*/** wklx,
  deny /sys/fs/c[^g]*/** wklx,
  deny /sys/fs/cg[^r]*/** wklx,
  deny /sys/firmware/** rwklx,
  deny /sys/devices/virtual/powercap/** rwklx,
  deny /sys/kernel/security/** rwklx,

  # allow processes within the container to trace each other,
  # provided all other LSM and yama setting allow it.
  ptrace (trace,tracedby,read,readby) peer=cri-containerd.apparmor.d,
  # Pyo: the same, for the stacked label.
  ptrace (trace,tracedby,read,readby) peer=cri-containerd.apparmor.d//&unconfined,
}
PYO_APPARMOR_PROFILE
  chmod 0644 "$f"
  apparmor_parser -r "$f"
}
apparmor_workaround

# k3s's memory reserve, as on the cluster's first server: k3s starts with it.
small_machine
export K3S_URL="https://$SERVER_IP:6443" K3S_TOKEN
quietly "Installing k3s and joining the cluster…" k3s_install "$K3S_DIR" agent ||
  { echo "k3s didn't install. Run the same command again." >&2; exit 1; }
if [ -n "$BUILDER" ]; then
  ok_line "Joined as $NODE_NAME, for builds only. The builder starts on it in a minute."
else
  ok_line "Joined as $NODE_NAME. It shows up in Pyo in a few seconds."
fi
