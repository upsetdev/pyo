#!/usr/bin/env bash
# Made by Pyo: joins this server to Pyo over your tailnet.
#
#   boot.sh PYO SERVER CLUSTER ROLE NAME
#
# Fetches pyo-server's bootstrap (server.sh) for this Pyo's release and
# runs `pyo-server boot` with the five values. pyo-server:
# 1. installs Tailscale from its pinned repository and joins your tailnet
#    with a single-use key;
# 2. trades a single-use code for this server's join details at Pyo, over
#    the tailnet (PYO: Pyo's tailnet door);
# 3. joins a cluster, connects a new cluster, or makes a sandbox server
#    (ROLE) with them. For a sandbox server CLUSTER is the sandbox
#    server's ID.
#
# The key and the code are the only secrets in this server's user data.
# They're in /run/pyo-boot (root only, in memory) and deleted once used.
# The join details never reach a file or a command line. The log is
# /var/log/pyo-join.log.
exec >>/var/log/pyo-join.log 2>&1
set -u
DIR=/run/pyo-boot
# Where server.sh is, and the release it runs. Pyo writes them here as it
# makes the server.
SERVER_SH="" # pyo:server-sh
RELEASE=() # pyo:release
trap 'rm -f "$DIR/tailscale-key" "$DIR/code" "$DIR/server.sh"' EXIT
say() { echo "$(date -u +%FT%TZ) $*"; }
fail() {
  say "Error: $*"
  exit 1
}

[ $# -eq 5 ] || fail "boot.sh takes five values: PYO SERVER CLUSTER ROLE NAME."
[ -n "$SERVER_SH" ] || fail "This boot script doesn't say where server.sh is. Delete this server in Pyo and make a new one."
say "Fetching $SERVER_SH"
curl -fsSL --retry 5 -o "$DIR/server.sh" "$SERVER_SH" || fail "Couldn't fetch $SERVER_SH."
say "Running pyo-server boot"
bash "$DIR/server.sh" boot "$@" ${RELEASE[@]+"${RELEASE[@]}"}
