#!/usr/bin/env bash
# Downloads pyo-server for one Pyo release, checks it, puts it in
# /usr/local/bin and runs it with the arguments it got. Pyo shows the
# command:
#
#   curl -fsSL https://pyo.dev/v/0.53.0/server.sh | bash -s -- sandbox pyos1_…
#
# Its own options, which also go on to pyo-server:
#
#   --version X      the release whose pyo-server it runs. The copy a
#                    release publishes knows its release without it.
#   --dev-commit C   instead of --version: the pyo-server CI published for
#                    commit C of Pyo's dev branch (a development build of
#                    Pyo gives this). Checked against that commit's
#                    release.json, signed by Pyo's dev images workflow.
#   --dev            with --bin FILE: runs the pyo-server you built
#                    yourself, unchecked. --bin FILE doesn't go on.
#
# The token (pyos1_…, pyoj1_…) goes to pyo-server in PYO_SERVER_TOKEN, not
# in its arguments. PYO_RELEASES names a mirror of Pyo's GitHub releases.
#
# The copy a release publishes carries the SHA-256 of that release's
# pyo-server on its pyo:server-pin lines, and checks the download against
# them. Any other copy (Pyo's own at <pyo>/install/server.sh, another
# release than its own, a development build) checks release.json's
# signature with cosign, for exactly that release's tag, and the download
# against the sum it lists.
#
# Everything is in functions and only the last line runs anything, so a
# download that stops halfway does nothing.
set -euo pipefail

# What scripts/release-manifest.ts writes in the copy a release publishes:
# this release's pyo-server sums. Empty here.
PYO_SERVER_SHA256_X86_64="" # pyo:server-pin x86_64
PYO_SERVER_SHA256_AARCH64="" # pyo:server-pin aarch64
# The largest pyo-server it downloads, as a verifier downloads a verifier.
SERVER_MAX=67108864
# cosign: the one on this machine, or else this pinned release of it,
# itself checked against its SHA-256 (as in deploy/sandbox.sh).
COSIGN_VERSION=v3.1.4
COSIGN_SHA256_AMD64=424e2c97d0b45fd7a6b608a87f090f35633f4c23ece5f092d48bba11aaf4bbfa
COSIGN_SHA256_ARM64=ade83b7aac62e131cacfe96d958948b2150cc9efec46a570a2649b8e27dedad2
# The release workflow at the tag v<version>, exactly: another release's
# signed release.json doesn't pass (pyo-sigstore's release_signer_for).
RELEASE_SIGNER=https://github.com/upsetdev/pyo/.github/workflows/release.yml@refs/tags/v
RELEASE_ISSUER=https://token.actions.githubusercontent.com
# A development build's files (--dev-commit): the OCI artifact
# DEV_FILES:<commit> on ghcr.io, from .github/workflows/dev-images.yml.
DEV_FILES=upsetdev/pyo-dev/release
DEV_SIGNER=https://github.com/upsetdev/pyo/.github/workflows/dev-images.yml@refs/heads/dev

defaults() {
  VERSION="" DEV_COMMIT="" DEV="" BIN_FILE="" BIN_GIVEN="" ARCH="" WORK="" SUM=""
  RELEASES=${PYO_RELEASES:-https://github.com/upsetdev/pyo/releases/download}
  DEST=/usr/local/bin
  REST=() PASS=()
}

# A step, in the scripts' pyo:progress style: "→ Downloading pyo-server
# 0.53.0…" while it runs, then "✓ Downloaded pyo-server 0.53.0" or
# "✗ Downloading pyo-server 0.53.0". Its output shows only when it fails.
paint() {
  if [ -t 1 ] && [ -z "${NO_COLOR:-}" ]; then printf '\033[%sm%s\033[0m' "$1" "$2"; else printf '%s' "$2"; fi
}
quietly() {
  local msg=$1 log rc=0 did
  shift
  log=$(mktemp)
  if [ -t 1 ]; then paint 36 →; printf ' %s' "$msg"; else printf '→ %s\n' "$msg"; fi
  "$@" >"$log" 2>&1 </dev/null || rc=$?
  [ ! -t 1 ] || printf '\r\033[K'
  if [ "$rc" = 0 ]; then
    did=${msg%…}
    case $did in Downloading*) did=Downloaded${did#Downloading} ;; Checking*) did=Checked${did#Checking} ;; esac
    paint 32 ✓
    printf ' %s\n' "$did"
  else
    paint 31 "✗ ${msg%…}"
    echo
    cat "$log" >&2
  fi
  rm -f "$log"
  return "$rc"
}

fail() {
  printf 'Error: %s\n' "$*" >&2
  exit 1
}

# The release this copy belongs to. scripts/release-manifest.ts writes it
# in the copy a release publishes, and Pyo in the copy it serves. Empty here.
stamped_release() {
  local release="" # pyo:release-version
  printf '%s\n' "$release"
}

# Its own options are read, and go on to pyo-server as they are, but for
# --bin FILE. A token leaves the arguments for PYO_SERVER_TOKEN, except in
# `token show`, whose argument it is. REST: the arguments without the
# token, for the run as root. PASS: what pyo-server gets.
parse_args() {
  local a tokens=0 cmd=${1:-}
  while [ $# -gt 0 ]; do
    a=$1
    case "$a" in
      --version) VERSION=${2:-} ;;
      --dev-commit) DEV_COMMIT=${2:-} ;;
      --dev) DEV=1 ;;
      --bin)
        BIN_GIVEN=1 BIN_FILE=${2:-}
        REST+=(--bin "$BIN_FILE")
        shift
        [ $# -eq 0 ] || shift
        continue
        ;;
    esac
    if [[ $a =~ ^pyo[a-z][0-9]+_ ]] && [ "$cmd" != token ]; then
      tokens=$((tokens + 1))
      export PYO_SERVER_TOKEN=$a
      shift
      continue
    fi
    REST+=("$a")
    PASS+=("$a")
    shift
  done
  [ "$tokens" -le 1 ] || fail "The command has more than one token. Copy the command from Pyo again."
  VERSION=${VERSION#v}
  [ -z "$VERSION" ] || [ -z "$DEV_COMMIT" ] || fail "Give --version or --dev-commit, not both. Copy the full command from Pyo."
  [ -z "$DEV_COMMIT" ] || [[ $DEV_COMMIT =~ ^[0-9a-f]{40}$ ]] || fail "--dev-commit takes a full commit hash: 40 hex digits. Copy the full command from Pyo."
  [ -z "$VERSION" ] || [[ $VERSION =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]] || fail "\"$VERSION\" isn't a release version, like 0.53.0."
  if [ -n "$BIN_GIVEN" ]; then
    [ -n "$DEV" ] || fail "--bin runs a pyo-server you built yourself, unchecked. Add --dev to say so."
    [ -f "$BIN_FILE" ] || fail "--bin takes the pyo-server you built, and \"$BIN_FILE\" isn't a file."
    return 0
  fi
  [ -n "$VERSION$DEV_COMMIT" ] || VERSION=$(stamped_release)
  [ -n "$VERSION$DEV_COMMIT" ] || fail "Give the Pyo release with --version, like 0.53.0. Copy the full command from Pyo."
}

# Root, or again with sudo. Piped from curl there's no file to run again,
# so the script travels as its functions plus the settings it sets outside
# them (SETTINGS, which scripts/server.test.sh checks against the script).
# sudo clears the environment, so every PYO_* variable goes along too. The
# token goes on sudo's standard input: sudo keeps its arguments, which
# anyone on the machine can read, for the whole run.
SETTINGS="PYO_SERVER_SHA256_X86_64 PYO_SERVER_SHA256_AARCH64 SERVER_MAX COSIGN_VERSION COSIGN_SHA256_AMD64 COSIGN_SHA256_ARM64 RELEASE_SIGNER RELEASE_ISSUER DEV_FILES DEV_SIGNER"
become_root() {
  [ "$(id -u)" = 0 ] && return 0
  command -v sudo >/dev/null || fail "Run this as root (there's no sudo)."
  printf '→ Pyo needs root. Asking sudo\n'
  local keep=() v settings
  for v in $(compgen -e -X '!PYO_*'); do
    [ "$v" = PYO_SERVER_TOKEN ] || keep+=("$v=${!v}")
  done
  # shellcheck disable=SC2086 # a list of names
  settings=$(declare -p SETTINGS $SETTINGS)
  # shellcheck disable=SC2016 # expanded by the new shell
  exec sudo env "${keep[@]}" bash -c "IFS= read -r PYO_SERVER_TOKEN || true; export PYO_SERVER_TOKEN; $settings; $(declare -f); main \"\$@\"" \
    server.sh "${REST[@]}" <<<"${PYO_SERVER_TOKEN:-}"
}

check_system() {
  [ "$(uname -s)" = Linux ] || fail "pyo-server runs on Linux, and this is $(uname -s)."
  case "$(uname -m)" in
    x86_64 | amd64) ARCH=x86_64 ;;
    aarch64 | arm64) ARCH=aarch64 ;;
    *) fail "pyo-server runs on x86-64 and arm64, and this is $(uname -m)." ;;
  esac
  local tool
  for tool in curl sha256sum install mktemp; do
    command -v "$tool" >/dev/null || fail "$tool is missing. Install it and run this again."
  done
}

# Whose pyo-server this is, for messages.
what() { if [ -n "$DEV_COMMIT" ]; then echo "the development build ${DEV_COMMIT:0:12}"; else echo "Pyo $VERSION"; fi; }

# Whether the pyo-server at $1 is the one asked for: it says the release
# (`pyo-server version`), or a development build's commit on its second line.
is_wanted() {
  local says
  says=$("$1" version 2>/dev/null) || return 1
  if [ -n "$DEV_COMMIT" ]; then
    [ "$(sed -n 2p <<<"$says")" = "commit $DEV_COMMIT" ]
  else
    [ "$says" = "$VERSION" ]
  fi
}

# URL into FILE: four tries 2 seconds apart, no larger than SERVER_MAX.
download() {
  local i
  for i in 1 2 3 4; do
    rm -f "$2"
    curl -fsSL --proto '=https,http' --max-time 300 --max-filesize "$SERVER_MAX" -o "$2" "$1" &&
      [ "$(wc -c <"$2")" -le "$SERVER_MAX" ] && return 0
    [ "$i" = 4 ] || sleep 2
  done
  rm -f "$2"
  return 1
}

# The pin on this copy's pyo:server-pin line, for its own release only.
pinned_sum() {
  [ -z "$DEV_COMMIT" ] && [ "$VERSION" = "$(stamped_release)" ] || return 0
  if [ "$ARCH" = aarch64 ]; then echo "$PYO_SERVER_SHA256_AARCH64"; else echo "$PYO_SERVER_SHA256_X86_64"; fi
}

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

# The release's release.json, once its signature checks out: signed by
# Pyo's release workflow at exactly this release's tag.
release_json() {
  local f
  for f in release.json release.json.sigstore.json; do
    quietly "Downloading the release's checksums…" curl -fsSL --proto '=https,http' --retry 3 -o "$WORK/$f" "$RELEASES/v$VERSION/$f" ||
      fail "Couldn't download $f of Pyo $VERSION. Check this machine's internet connection and run the same command again."
  done
  find_cosign
  quietly "Checking the release's signature…" "$COSIGN" verify-blob --bundle "$WORK/release.json.sigstore.json" \
    --certificate-identity "$RELEASE_SIGNER$VERSION" --certificate-oidc-issuer "$RELEASE_ISSUER" "$WORK/release.json" ||
    fail "release.json's signature doesn't check out: it isn't the one Pyo's release workflow signed for $VERSION. Nothing was changed."
}

# A development build's release.json, once its signature checks out: the
# one .github/workflows/dev-images.yml signed on dev (exactly that
# identity), for this commit. Anyone may pull it with an anonymous token.
# Its manifest names each file's blob ("org.opencontainers.image.title").
dev_release_json() {
  local short=${DEV_COMMIT:0:12} f digest
  local none="ghcr.io has no pyo-server for the development build $short. CI publishes it for commits on dev that pass. Use a build of a newer commit, or a release."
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
  curl -fsSL --proto '=https' --proto-redir '=https' --retry 3 --max-filesize "$SERVER_MAX" -H "Authorization: Bearer $DEV_TOKEN" \
    -H 'Accept: application/vnd.oci.image.manifest.v1+json' -o "$2" "https://ghcr.io/v2/$DEV_FILES/$1"
}

# The SHA-256 of this architecture's pyo-server in the checked
# release.json ("server", written pretty-printed).
release_sum() {
  sed -n '/^  "server": {/,/^  }/s/^    "linux-'"$ARCH"'": "\([0-9a-f]\{64\}\)",*$/\1/p' "$WORK/release.json" | head -n1
}

# The SHA-256 to check the download against, into SUM: the pin, else the
# signed release.json's.
expected_sum() {
  SUM=$(pinned_sum)
  [ -z "$SUM" ] || return 0
  if [ -n "$DEV_COMMIT" ]; then dev_release_json; else release_json; fi
  SUM=$(release_sum)
  [ -n "$SUM" ] || fail "$(what) doesn't list pyo-server's checksum for this processor, so it can't be checked. Use a newer release."
}

# The asked-for pyo-server, checked, into $WORK/pyo-server.
fetch() {
  local f=$WORK/pyo-server name
  name=$([ -n "$DEV_COMMIT" ] && echo "pyo-server ${DEV_COMMIT:0:12}" || echo "pyo-server $VERSION")
  expected_sum
  if [ -n "$DEV_COMMIT" ]; then
    quietly "Downloading $name…" dev_get "blobs/sha256:$SUM" "$f" ||
      fail "Couldn't download the development build's pyo-server from ghcr.io. Run the same command again."
  else
    quietly "Downloading $name…" download "$RELEASES/v$VERSION/pyo-server-linux-$ARCH" "$f" ||
      fail "Couldn't download pyo-server for $(what). Check this machine's internet connection and run the same command again."
  fi
  echo "$SUM  $f" | sha256sum -c --quiet - >/dev/null 2>&1 ||
    fail "The downloaded pyo-server doesn't match its checksum. Nothing was changed. Run the same command again."
  chmod 755 "$f"
  is_wanted "$f" || fail "The downloaded pyo-server doesn't run on this machine, or isn't $(what). Nothing was changed."
}

# Beside the old one first, then renamed over it: never half a binary. Not
# in /tmp, which may not run programs.
put_in_place() {
  install -d -m 755 "$DEST"
  install -m 755 "$1" "$DEST/.pyo-server.new"
  mv -f "$DEST/.pyo-server.new" "$DEST/pyo-server"
}

cleanup() { [ -z "${WORK:-}" ] || rm -rf "$WORK"; }

main() {
  # Again here: after sudo, only the functions and SETTINGS came along.
  set -euo pipefail
  defaults
  parse_args "$@"
  become_root
  check_system
  if [ -n "$BIN_GIVEN" ]; then
    put_in_place "$BIN_FILE"
    echo "pyo-server from $BIN_FILE isn't checked (--dev)."
  elif ! is_wanted "$DEST/pyo-server"; then
    WORK=$(mktemp -d)
    trap cleanup EXIT
    fetch
    put_in_place "$WORK/pyo-server"
    cleanup
    trap - EXIT
  fi
  exec "$DEST/pyo-server" "${PASS[@]}"
}

main "$@"
